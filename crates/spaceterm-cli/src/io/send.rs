//! `pane send`: type text or keys into a running Terminal Session. It never starts a shell.
//!
//! Send binds without a size, so the Pane keeps its size and Active Client, focuses the
//! terminal, and writes its input in batches.
//! Delivery is confirmed once a frame or progress reports the last Input serial written to the
//! PTY. Input is never replayed: a connection lost before then is `input_unconfirmed`.
use super::channel::{self, Channel, Claimed, Event};
use super::keys;
use super::{Deadline, Done, PaneTarget, link_failure, session_failure};
use crate::args::SendArgs;
use crate::contract::{
    Code, Delivery, Details, Failure, PaneSend, SessionStateName, UsageDetails, UsageKind,
    from_core_error,
};
use spaceterm_core::connection::link::CoreLink;
use spaceterm_core::pane::{AttachmentClaim, FocusTarget, PasteOutcome};
use spaceterm_core::protocol::limits::MAX_PASTE_BYTES;
use spaceterm_core::protocol::{InputEvent, InputOutcome, Refusal};
use std::io::Read;
use std::time::Duration;

/// `pane send` gives up after this long.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// The focus generation a command's claim uses. Each claim starts from no focus.
const GENERATION: u64 = 1;

/// What one `pane send` types.
enum Typing {
    Keys(Vec<spaceterm_core::pane::Key>),
    Paste(String, Vec<spaceterm_core::pane::Key>),
}

fn usage(argument: &str) -> Failure {
    Failure::with(
        Code::InvalidArguments,
        Details::Usage(UsageDetails {
            argument: Some(argument.into()),
            kind: UsageKind::InvalidValue,
        }),
    )
}

/// The input the arguments name. `-` with `--paste` reads stdin, up to 1 MiB.
fn typing(args: &SendArgs, stdin: &mut dyn Read) -> Result<Typing, Failure> {
    if args.paste {
        let text = match args.text.as_deref() {
            Some("-") => {
                let mut bytes = Vec::new();
                stdin
                    .take(MAX_PASTE_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| usage("<TEXT>"))?;
                if bytes.len() > MAX_PASTE_BYTES {
                    return Err(usage("<TEXT>"));
                }
                String::from_utf8(bytes).map_err(|_| usage("<TEXT>"))?
            }
            Some(text) => text.to_owned(),
            None => return Err(usage("<TEXT>")),
        };
        let enter = if args.enter {
            keys::parse(&["Enter".into()])?
        } else {
            Vec::new()
        };
        return Ok(Typing::Paste(text, enter));
    }
    let mut typed = args.text.as_deref().map(keys::typed).unwrap_or_default();
    typed.extend(keys::parse(&args.keys)?);
    if args.enter {
        typed.extend(keys::parse(&["Enter".to_owned()])?);
    }
    if typed.is_empty() {
        return Err(usage("<TEXT>"));
    }
    Ok(Typing::Keys(typed))
}

/// Binds the target's running Session for input on a new channel. It never starts one, never
/// sizes the Pane and never becomes its Active Client.
pub(crate) fn claim_running(
    link: &CoreLink,
    target: &PaneTarget,
    deadline: Deadline,
) -> Result<(Channel, spaceterm_core::pane::Lease), Failure> {
    let channel = Channel::open(link)?;
    let claim = AttachmentClaim::Select { explicit: false };
    match channel.claim(target, claim, deadline)? {
        Claimed::Attached(lease) => Ok((channel, lease)),
        Claimed::Restored(restored) if restored.session_ended.is_some() => {
            Err(session_failure(Code::SessionEnded, SessionStateName::Ended))
        }
        Claimed::Restored(_) => Err(session_failure(
            Code::SessionNotStarted,
            SessionStateName::NotStarted,
        )),
    }
}

/// A discarded Input message, as a failure.
pub(crate) fn discarded(refusal: Refusal) -> Failure {
    match refusal {
        Refusal::Stale => Failure::new(Code::SessionChanged),
        Refusal::Unsupported => usage("<TEXT>"),
        refusal => from_core_error(refusal.into()),
    }
}

/// `pane send`.
pub fn send(
    link: &CoreLink,
    target: &PaneTarget,
    args: &SendArgs,
    stdin: &mut dyn Read,
    deadline: Deadline,
) -> Done<PaneSend> {
    let deadline = deadline.or(DEFAULT_TIMEOUT);
    let typing = match typing(args, stdin) {
        Ok(typing) => typing,
        Err(failure) => return Done::failed(failure),
    };
    if let Err(failure) = super::fence(target, args.session.as_ref()) {
        return Done::failed(failure);
    }
    if let Err(failure) = crate::interrupt::dispatch() {
        return Done::failed(failure);
    }
    let (mut channel, lease) = match claim_running(link, target, deadline) {
        Ok(claimed) => claimed,
        Err(failure) => return Done::failed(failure),
    };
    if let Some(prefix) = &args.session
        && !super::hex(&lease.session).starts_with(prefix.as_str())
    {
        return Done::failed(Failure::new(Code::SessionChanged));
    }
    if let Err(failure) = crate::interrupt::dispatch() {
        channel.keep();
        return Done::failed(failure);
    }
    let result = deliver(&mut channel, typing, args.allow_unsafe_paste, deadline);
    let done = |serial, delivered, failure| Done {
        data: Some(PaneSend {
            target: target.steps.clone(),
            input: Delivery { serial, delivered },
        }),
        warnings: Vec::new(),
        failure,
    };
    let done = match result {
        Ok(serial) => done(serial, true, None),
        Err((serial, failure)) => done(serial, false, Some(failure)),
    };
    // The process ends without releasing; its binding ends with the connection.
    channel.keep();
    done
}

/// Writes the input and waits until the PTY accepted its last serial. On failure, returns the
/// last serial sent with the failure.
fn deliver(
    channel: &mut Channel,
    typing: Typing,
    allow_unsafe_paste: bool,
    deadline: Deadline,
) -> Result<u32, (u32, Failure)> {
    channel.show().map_err(|failure| (0, failure))?;
    crate::interrupt::dispatch().map_err(|failure| (0, failure))?;
    let handle = channel.handle();
    let mut last = handle
        .input(GENERATION, vec![InputEvent::Focus(FocusTarget::Terminal)])
        .map_err(|error| (0, link_failure(error)))?;
    let mut after_paste = Vec::new();
    let pasting = match typing {
        Typing::Keys(keys) => {
            for batch in keys::batches(keys) {
                last = handle
                    .input(GENERATION, batch.into_iter().map(InputEvent::Key).collect())
                    .map_err(|error| (last, unconfirmed_or(link_failure(error))))?;
            }
            false
        }
        Typing::Paste(text, enter) => {
            after_paste = enter;
            last = handle
                .paste(GENERATION, &text)
                .map_err(|error| (last, unconfirmed_or(link_failure(error))))?;
            true
        }
    };
    let mut paste_settled = !pasting;
    let mut paste_cancelled = false;
    loop {
        if paste_settled && channel.input >= last {
            if after_paste.is_empty() {
                return Ok(last);
            }
            if crate::interrupt::dispatch().is_err() {
                // The paste is delivered. Settle that input without appending Enter.
                return Ok(last);
            }
            last = channel
                .handle()
                .input(
                    GENERATION,
                    std::mem::take(&mut after_paste)
                        .into_iter()
                        .map(InputEvent::Key)
                        .collect(),
                )
                .map_err(|error| (last, unconfirmed_or(link_failure(error))))?;
        }
        match channel.next(deadline).map_err(|failure| (last, failure))? {
            None => return Err((last, deadline.timeout())),
            Some(Event::Input { serial, outcome }) if serial == last => match outcome {
                InputOutcome::Discarded(refusal) => return Err((last, discarded(refusal))),
                InputOutcome::Paste(PasteOutcome::Written) => paste_settled = true,
                InputOutcome::Paste(PasteOutcome::ConfirmationRequired(confirmation)) => {
                    paste_cancelled = crate::interrupt::dispatch().is_err();
                    // Interruption withdraws an uncommitted paste even with prior consent.
                    last = channel
                        .handle()
                        .input(
                            GENERATION,
                            vec![InputEvent::ResolvePaste {
                                id: confirmation.id,
                                confirm: allow_unsafe_paste && !paste_cancelled,
                            }],
                        )
                        .map_err(|error| (last, unconfirmed_or(link_failure(error))))?;
                    if !allow_unsafe_paste && !paste_cancelled {
                        return Err((last, Failure::new(Code::PasteConfirmationRequired)));
                    }
                }
                InputOutcome::Paste(PasteOutcome::Rejected(_)) => {
                    return Err((last, usage("<TEXT>")));
                }
                InputOutcome::Paste(PasteOutcome::Cancelled | PasteOutcome::Stale) => {
                    if paste_cancelled {
                        return Err((last, Failure::new(Code::Interrupted)));
                    }
                    return Err((last, Failure::new(Code::SessionChanged)));
                }
            },
            Some(Event::Input {
                outcome: InputOutcome::Discarded(refusal),
                ..
            }) => return Err((last, discarded(refusal))),
            Some(Event::Ended(event)) => return Err((last, channel::ended(&event))),
            Some(Event::Closed(_)) => return Err((last, Failure::new(Code::InputUnconfirmed))),
            Some(_) => {}
        }
    }
}

/// Input that may have left before the link failed is unconfirmed.
fn unconfirmed_or(failure: Failure) -> Failure {
    if failure.code == Code::Unreachable {
        Failure::new(Code::InputUnconfirmed)
    } else {
        failure
    }
}
