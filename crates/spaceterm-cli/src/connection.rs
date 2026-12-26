//! `spaceterm machine`: the CLI's Saved Connections, pairing, and machine route selection.
pub mod route;
mod terminal;
use crate::args::{Global, MachineCommand};
use crate::contract::Mode;
use crate::contract::{
    self, Code, ComparisonEvent, Confirmation, Details, Empty, Envelope, Failure, ListedMachine,
    MachineAdd, MachineList, MachineRemove, MachineRename, OutputError, Revocation, UsageDetails,
    UsageKind, Warning, WarningCode, WarningDetails,
};
use crate::state::{CliState, RouteKey};
use connections::enrollment::{self, PairingClient, PairingNetwork};
use serde::Serialize;
use serde_json::Value;
use spaceterm_client::{
    self as connections, ConnectionStore, CredentialError, CredentialStore, SavedConnection,
    StoreError,
};
use spaceterm_core::direct::{DirectError, Invitation};
use spaceterm_core::pane::control::MAX_CLIENT_NAME_CHARS;
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

pub use connections::enrollment::CredentialProvider;
use connections::enrollment::SelectedCredentials;
pub struct CliCredentials<'a> {
    identity: &'a str,
    private_file: std::cell::Cell<bool>,
}
impl<'a> CliCredentials<'a> {
    pub fn new(identity: &'a str) -> Self {
        Self {
            identity,
            private_file: std::cell::Cell::new(false),
        }
    }
    pub fn report<D: Serialize>(&self, envelope: &mut Envelope<D>) {
        if self.private_file.get() {
            envelope.warnings.push(Warning::new(
                WarningCode::PrivateCredentialFile,
                WarningDetails::None,
            ));
        }
    }
}
impl CredentialProvider for CliCredentials<'_> {
    fn select(&self) -> Result<SelectedCredentials, CredentialError> {
        let (kind, store) =
            spaceterm_core::native_client::credentials::for_cli_enrollment(self.identity)?;
        self.notice(kind);
        Ok((kind, store))
    }
    fn open(
        &self,
        kind: connections::StoreKind,
    ) -> Result<Arc<dyn CredentialStore>, CredentialError> {
        let store =
            spaceterm_core::native_client::credentials::for_cli_record(self.identity, kind)?;
        self.notice(kind);
        Ok(store)
    }
}
impl CliCredentials<'_> {
    fn notice(&self, kind: connections::StoreKind) {
        self.private_file
            .set(self.private_file.get() || kind == connections::StoreKind::PrivateFile);
    }
}
/// Reading held outcomes never admits a connection or settles a journal.
pub trait HeldOutcomes {
    fn count(&self, route: &[u8; 32]) -> Result<u32, Failure>;
}
struct NativeHeld<'a>(&'a str);
impl HeldOutcomes for NativeHeld<'_> {
    fn count(&self, route: &[u8; 32]) -> Result<u32, Failure> {
        let state = CliState::open(self.0).map_err(contract::from_core_error)?;
        let held = state
            .held(&RouteKey::Paired(*route))
            .map_err(contract::from_core_error)?;
        Ok(held.into_iter().fold(0u32, |total, identity| {
            total
                .saturating_add(identity.operations)
                .saturating_add(identity.runs)
        }))
    }
}

pub trait InteractionIo {
    fn interactive(&self) -> bool;
    fn interrupted(&self) -> bool;
    fn invitation(&mut self, deadline: Instant) -> Result<Zeroizing<String>, Failure>;
    fn consent(&mut self, invitation: &Invitation, deadline: Instant) -> Result<bool, Failure>;
    fn confirm_removal(&mut self, name: &str, deadline: Instant) -> Result<bool, Failure>;
    /// Shows the Comparison Code, waiting for a slow stderr reader until `deadline`.
    fn comparison(
        &mut self,
        event: &ComparisonEvent,
        json: bool,
        deadline: Instant,
    ) -> Result<(), OutputError>;
    fn wait(&mut self, duration: Duration);
}

/// One final envelope. `connection add --json` emits its comparison event through `InteractionIo` first.
pub struct CommandOutput {
    /// The envelope as `--json` prints it.
    pub envelope: Value,
    pub exit: u8,
    lines: Vec<String>,
    erased: Envelope<Value>,
}
impl CommandOutput {
    fn envelope<D: Serialize>(envelope: Envelope<D>, lines: Vec<String>) -> Self {
        let erased = envelope.erased();
        match serde_json::to_value(&erased) {
            Ok(value) => Self {
                envelope: value,
                exit: erased.exit(),
                lines,
                erased,
            },
            Err(_) => Self::failure("", Code::OutputFailed.into()),
        }
    }
    fn failure(command: &str, failure: Failure) -> Self {
        Self::envelope(
            Envelope::error(command, None, failure, Empty {}),
            Vec::new(),
        )
    }
    pub fn render(&self, mode: Mode, output: &mut impl Write, errors: &mut impl Write) -> u8 {
        // The comparison event already met a broken pipe.
        if self.exit == contract::EXIT_BROKEN_PIPE {
            return self.exit;
        }
        let text: String = self.lines.iter().map(|line| format!("{line}\n")).collect();
        contract::render(
            &self.erased,
            &text,
            "",
            mode,
            crate::interrupt::finish(self.exit),
            output,
            errors,
        )
    }
}

pub fn execute(command: &MachineCommand, global: &Global, identity: &str) -> CommandOutput {
    let path = command_path(command);
    let environment = if global.machine.is_none() {
        std::env::var_os("SPACETERM_MACHINE")
    } else {
        None
    };
    let environment = match environment
        .as_ref()
        .map(|value| value.to_str().ok_or_else(|| usage("--machine")))
        .transpose()
    {
        Ok(environment) => environment,
        Err(failure) => return CommandOutput::failure(path, failure),
    };
    match route::selected(global.machine.as_deref(), environment) {
        Ok("local") => {}
        Ok(_) => return CommandOutput::failure(path, usage("--machine")),
        Err(failure) => return CommandOutput::failure(path, failure),
    }
    let root = match spaceterm_core::cli_state_root(identity) {
        Ok(root) => root,
        Err(error) => return CommandOutput::failure(path, contract::from_core_error(error)),
    };
    let store = spaceterm_core::native_client::connection_store(root);
    let mut io = match terminal::Terminal::new(!global.json && !global.no_input) {
        Ok(io) => io,
        Err(failure) => return CommandOutput::failure(path, failure),
    };
    let credentials = CliCredentials::new(identity);
    let mut result = Connections {
        identity,
        global,
        store: &store,
        credentials: &credentials,
        held: &NativeHeld(identity),
        network: &enrollment::NativeNetwork,
        io: &mut io,
    }
    .run(command);
    credentials.report(&mut result.erased);
    result.envelope = serde_json::to_value(&result.erased).unwrap_or_default();
    result
}

pub struct Connections<'a> {
    pub identity: &'a str,
    pub global: &'a Global,
    pub store: &'a ConnectionStore,
    pub credentials: &'a dyn CredentialProvider,
    pub held: &'a dyn HeldOutcomes,
    pub network: &'a dyn PairingNetwork,
    pub io: &'a mut dyn InteractionIo,
}

impl Connections<'_> {
    pub fn run(&mut self, command: &MachineCommand) -> CommandOutput {
        let path = command_path(command);
        if self
            .global
            .machine
            .as_deref()
            .is_some_and(|machine| machine != "local")
        {
            return CommandOutput::failure(path, usage("--machine"));
        }
        let duration =
            self.global
                .timeout
                .unwrap_or(if matches!(command, MachineCommand::Add { .. }) {
                    Duration::from_secs(300)
                } else {
                    Duration::from_secs(30)
                });
        let deadline = Instant::now() + duration;
        let result = match command {
            MachineCommand::List => self.list(),
            MachineCommand::Rename { old, new } => self.rename(old, new, deadline),
            MachineCommand::Add {
                name,
                trust,
                address,
            } => self.add(name.as_deref(), *trust, address.as_deref(), deadline),
            MachineCommand::Remove { name, confirm } => {
                self.remove(name, confirm.as_deref(), deadline)
            }
        };
        result.unwrap_or_else(|failure| CommandOutput::failure(path, failure))
    }
    fn allows_input(&self) -> bool {
        !self.global.json && !self.global.no_input && self.io.interactive()
    }
    fn checkpoint(&self, deadline: Instant) -> Result<(), Failure> {
        if self.io.interrupted() {
            Err(Code::Interrupted.into())
        } else if Instant::now() >= deadline {
            Err(Code::Timeout.into())
        } else {
            Ok(())
        }
    }
    fn pause(&mut self, duration: Duration, deadline: Instant) -> Result<(), Failure> {
        let until = (Instant::now() + duration).min(deadline);
        while Instant::now() < until {
            self.checkpoint(deadline)?;
            self.io.wait(
                until
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(100)),
            );
        }
        self.checkpoint(deadline)
    }
    fn list(&self) -> Result<CommandOutput, Failure> {
        let mut rows = self.store.load().map_err(store_failure)?;
        rows.extend(self.store.pending().map_err(store_failure)?);
        let mut machines = Vec::with_capacity(rows.len());
        for row in rows {
            machines.push(ListedMachine {
                name: row.name.clone(),
                route: format!("id:{}", hex(&row.route)),
                id: hex(&row.paired.pin.core),
                endpoint: row.endpoint.clone(),
                fingerprint: row.paired.pin.fingerprint(),
                store: store_kind(row.credential_store),
                unpair_pending: row.unpair == connections::UnpairState::Pending,
                held_outcomes: self.held.count(&row.route)?,
            });
        }
        machines.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then(left.route.cmp(&right.route))
        });
        let lines = machines
            .iter()
            .map(|row| {
                format!(
                    "{}\t{}\tid:{}\t{}\t{}\t{}{}\theld outcomes: {}",
                    row.name,
                    row.route,
                    row.id,
                    row.endpoint,
                    row.fingerprint,
                    kind_name(row.store),
                    if row.unpair_pending {
                        "\tunpair pending"
                    } else {
                        ""
                    },
                    row.held_outcomes
                )
            })
            .collect();
        Ok(CommandOutput::envelope(
            Envelope::ok("machine.list", None, MachineList { machines }),
            lines,
        ))
    }
    fn rename(&self, old: &str, new: &str, deadline: Instant) -> Result<CommandOutput, Failure> {
        for (name, argument) in [(old, "<OLD>"), (new, "<NEW>")] {
            if !connections::valid_name(name) {
                return Err(reserved_name_for(argument));
            }
        }
        self.checkpoint(deadline)?;
        let renamed = self
            .store
            .transaction(deadline, &|| self.io.interrupted())
            .rename(old, new)
            .map_err(|error| match error {
                StoreError::NameTaken => reserved_name_for("<NEW>"),
                other => store_failure(other),
            })?;
        Ok(CommandOutput::envelope(
            Envelope::ok(
                "machine.rename",
                None,
                MachineRename {
                    previous_name: old.to_owned(),
                    name: renamed.name,
                    route: format!("id:{}", hex(&renamed.route)),
                },
            ),
            vec![format!("Renamed {old} to {new}.")],
        ))
    }
    fn add(
        &mut self,
        name: Option<&str>,
        trust: bool,
        address: Option<&str>,
        deadline: Instant,
    ) -> Result<CommandOutput, Failure> {
        if let Some(name) = name
            && !connections::valid_name(name)
        {
            return Err(reserved_name());
        }
        if let Some(address) = address {
            spaceterm_core::direct::Endpoint::parse(
                address,
                spaceterm_core::direct::default_port(self.identity),
            )
            .map_err(|_| usage("--address"))?;
        }
        if !trust && !self.allows_input() {
            return Err(Code::InteractionRequired.into());
        }
        self.checkpoint(deadline)?;
        let link = self.io.invitation(deadline)?;
        let mut invitation = Invitation::parse(&link).map_err(contract::from_direct_error)?;
        // ADR 0029: both clients refuse another edition's invitation as an identity mismatch.
        if invitation.machine_pin().build != self.identity {
            return Err(contract::from_direct_error(DirectError::IdentityMismatch));
        }
        if let Some(address) = address {
            invitation = invitation
                .with_address(address)
                .map_err(contract::from_direct_error)?;
        }
        let name = name
            .map(str::to_owned)
            .unwrap_or_else(|| slug(invitation.machine_name()));
        if !connections::valid_name(&name) {
            return Err(reserved_name());
        }
        // Validate uniqueness before credential access. The guarded reservation rechecks it.
        if self
            .store
            .load()
            .map_err(store_failure)?
            .iter()
            .any(|row| row.name == name)
        {
            return Err(reserved_name());
        }
        if !trust && !self.io.consent(&invitation, deadline)? {
            return Err(Code::InteractionRequired.into());
        }
        self.checkpoint(deadline)?;
        let client = PairingClient {
            store: self.store,
            credentials: self.credentials,
            network: self.network,
        };
        let pending = client
            .recover_while(deadline, &|| self.io.interrupted())
            .map_err(pairing_failure)?;
        self.checkpoint(deadline)?;
        let computer = spaceterm_core::pane::control::this_computer();
        let computer: String = computer
            .as_str()
            .chars()
            .take(MAX_CLIENT_NAME_CHARS - 4)
            .collect();
        let mut joining = client
            .begin(
                &invitation,
                name,
                format!("{computer} CLI").into(),
                deadline,
                &|| self.io.interrupted(),
            )
            .map_err(|error| match error {
                enrollment::Error::Store(StoreError::NameTaken) => Code::Changed.into(),
                other => pairing_failure(other),
            })?;
        let attempt = (|| -> Result<CommandOutput, Failure> {
            let comparison = loop {
                self.checkpoint(deadline)?;
                match joining.submit(&|| self.io.interrupted()) {
                    Ok(code) => break code,
                    Err(enrollment::Error::Direct(DirectError::Transport)) => {
                        self.pause(Duration::from_secs(2), deadline)?
                    }
                    Err(error) => return Err(pairing_failure(error)),
                }
            };
            let event = ComparisonEvent::new(
                comparison.to_string(),
                timestamp(invitation.expires_at_unix_seconds())?,
            );
            match self.io.comparison(&event, self.global.json, deadline) {
                Ok(()) => {}
                Err(OutputError::BrokenPipe) => {
                    let mut result =
                        CommandOutput::failure("machine.add", Code::OutputFailed.into());
                    result.exit = contract::EXIT_BROKEN_PIPE;
                    return Ok(result);
                }
                Err(OutputError::Failed) => {
                    self.checkpoint(deadline)?;
                    return Err(Code::OutputFailed.into());
                }
            }
            loop {
                self.checkpoint(deadline)?;
                match joining.finish(&|| self.io.interrupted()) {
                    Ok(Some(connection)) => {
                        let data = MachineAdd {
                            machine: connection_data(&connection),
                        };
                        let lines = vec![format!(
                            "Saved {} ({}) at {}.",
                            connection.name,
                            hex(&connection.route),
                            connection.endpoint
                        )];
                        let failure = if self.io.interrupted() {
                            Some(Failure::new(Code::Interrupted))
                        } else if Instant::now() >= deadline {
                            Some(Failure::new(Code::Timeout))
                        } else {
                            None
                        };
                        let mut envelope = if let Some(failure) = &failure {
                            Envelope::error("machine.add", None, failure.clone(), data)
                        } else {
                            Envelope::ok("machine.add", None, data)
                        };
                        if pending > 0 {
                            envelope.warnings.push(pending_warning());
                        }
                        return Ok(CommandOutput::envelope(envelope, lines));
                    }
                    Ok(None) | Err(enrollment::Error::Direct(DirectError::Transport)) => {
                        self.pause(Duration::from_secs(2), deadline)?
                    }
                    Err(error) => return Err(pairing_failure(error)),
                }
            }
        })();
        match attempt {
            Ok(result) if result.exit == 0 => Ok(result),
            Ok(result) => {
                let _ = joining.cancel(Instant::now() + Duration::from_secs(5));
                Ok(result)
            }
            Err(failure) => {
                if joining
                    .cancel(Instant::now() + Duration::from_secs(5))
                    .is_err()
                {
                    return Err(Code::OutcomeUnconfirmed.into());
                }
                Err(failure)
            }
        }
    }
    fn remove(
        &mut self,
        name: &str,
        confirm: Option<&str>,
        deadline: Instant,
    ) -> Result<CommandOutput, Failure> {
        if !connections::valid_name(name) {
            return Err(reserved_name());
        }
        let supplied = confirm.map(parse_token).transpose()?;
        self.checkpoint(deadline)?;
        let now = unix_now()?;
        let token = if let Some(token) = supplied {
            token
        } else {
            let preview = self
                .store
                .transaction(deadline, &|| self.io.interrupted())
                .preview_remove(name, now)
                .map_err(store_failure)?;
            if self.allows_input() {
                if !self.io.confirm_removal(name, deadline)? {
                    return Err(Code::InteractionRequired.into());
                }
                preview.token
            } else {
                #[derive(Serialize)]
                struct Effects {
                    machine: contract::SavedMachine,
                    unpairs_this_device: bool,
                }
                let token = format!("c1-{}", hex(&preview.token));
                let lines = vec![
                    format!(
                        "Remove {} and unpair this device from it at {}.",
                        preview.connection.name, preview.connection.endpoint
                    ),
                    format!(
                        "Confirm with: spaceterm machine remove {} --confirm {token}",
                        crate::shell::word(name)
                    ),
                ];
                let envelope = Envelope::confirmation(
                    "machine.remove",
                    None,
                    Confirmation {
                        token,
                        expires_at: timestamp(preview.expires)?,
                        effects: Effects {
                            machine: connection_data(&preview.connection),
                            unpairs_this_device: true,
                        },
                    },
                );
                return Ok(CommandOutput::envelope(envelope, lines));
            }
        };
        self.checkpoint(deadline)?;
        let removed = self
            .store
            .transaction(deadline, &|| self.io.interrupted())
            .confirm_remove(name, &token, unix_now()?)
            .map_err(|error| {
                if error == StoreError::Unavailable {
                    Failure::new(Code::OutcomeUnconfirmed)
                } else {
                    store_failure(error)
                }
            })?;
        let client = PairingClient {
            store: self.store,
            credentials: self.credentials,
            network: self.network,
        };
        let _ = client.recover_while(deadline, &|| self.io.interrupted());
        let pending = self
            .store
            .pending()
            .map_err(|_| Failure::new(Code::OutcomeUnconfirmed))?
            .iter()
            .any(|row| row.route == removed.route);
        let data = MachineRemove {
            removed: removed.name.clone(),
            revocation: if pending {
                Revocation::Pending
            } else {
                Revocation::Confirmed
            },
        };
        let failure = self.io.interrupted().then(|| {
            Failure::new(if pending {
                Code::OutcomeUnconfirmed
            } else {
                Code::Interrupted
            })
        });
        let mut envelope = if let Some(failure) = &failure {
            Envelope::error("machine.remove", None, failure.clone(), data)
        } else {
            Envelope::ok("machine.remove", None, data)
        };
        if pending {
            envelope.warnings.push(pending_warning());
        }
        Ok(CommandOutput::envelope(
            envelope,
            vec![format!(
                "Removed {}. Revocation {}.",
                removed.name,
                if pending { "pending" } else { "confirmed" }
            )],
        ))
    }
}

fn command_path(command: &MachineCommand) -> &'static str {
    match command {
        MachineCommand::Add { .. } => "machine.add",
        MachineCommand::List => "machine.list",
        MachineCommand::Rename { .. } => "machine.rename",
        MachineCommand::Remove { .. } => "machine.remove",
    }
}
pub(super) fn usage(argument: &str) -> Failure {
    Failure::with(
        Code::InvalidArguments,
        Details::Usage(UsageDetails {
            argument: Some(argument.to_owned()),
            kind: UsageKind::InvalidValue,
        }),
    )
}
fn reserved_name() -> Failure {
    reserved_name_for("<NAME>")
}
fn reserved_name_for(argument: &str) -> Failure {
    Failure::with(
        Code::InvalidArguments,
        Details::Usage(UsageDetails {
            argument: Some(argument.into()),
            kind: UsageKind::ReservedName,
        }),
    )
}
pub(super) fn store_failure(error: StoreError) -> Failure {
    match error {
        StoreError::Timeout => Code::Timeout.into(),
        StoreError::Interrupted => Code::Interrupted.into(),
        StoreError::Unavailable => Code::StorageUnavailable.into(),
        StoreError::Changed => Code::Changed.into(),
        StoreError::NameTaken => reserved_name(),
        StoreError::NotFound => Failure::with(
            Code::NotFound,
            Details::Target(contract::TargetDetails::level(contract::Level::Machine)),
        ),
    }
}
pub(super) fn credential_failure(error: CredentialError) -> Failure {
    match error {
        CredentialError::InteractionRequired => Code::CredentialInteractionRequired.into(),
        CredentialError::Unavailable => Code::CredentialUnavailable.into(),
    }
}
fn pairing_failure(error: enrollment::Error) -> Failure {
    match error {
        enrollment::Error::Credential(error) => credential_failure(error),
        enrollment::Error::Store(error) => store_failure(error),
        enrollment::Error::Direct(error) => contract::from_direct_error(error),
        enrollment::Error::Busy => Code::IdentityBusy.into(),
        enrollment::Error::Unconfirmed => Code::OutcomeUnconfirmed.into(),
    }
}
pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn parse_token(text: &str) -> Result<[u8; 32], Failure> {
    let text = text
        .strip_prefix("c1-")
        .filter(|text| text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| usage("--confirm"))?;
    let mut token = [0; 32];
    for (byte, value) in token.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        let value = std::str::from_utf8(value).map_err(|_| usage("--confirm"))?;
        *byte = u8::from_str_radix(value, 16).map_err(|_| usage("--confirm"))?;
    }
    Ok(token)
}
fn slug(name: &str) -> String {
    let mut slug = String::new();
    for character in name.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() == 128 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() || slug == "local" {
        "machine".into()
    } else {
        slug.into()
    }
}
fn timestamp(seconds: u64) -> Result<String, Failure> {
    let seconds = i64::try_from(seconds).map_err(|_| Failure::new(Code::ProtocolError))?;
    Ok(jiff::Timestamp::from_second(seconds)
        .map_err(|_| Failure::new(Code::ProtocolError))?
        .to_string())
}
fn unix_now() -> Result<u64, Failure> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| Code::StorageUnavailable.into())
}
fn store_kind(kind: connections::StoreKind) -> contract::StoreKind {
    match kind {
        connections::StoreKind::Keychain => contract::StoreKind::Keychain,
        connections::StoreKind::SecretService => contract::StoreKind::SecretService,
        connections::StoreKind::PrivateFile => contract::StoreKind::PrivateFile,
    }
}
fn kind_name(kind: contract::StoreKind) -> &'static str {
    match kind {
        contract::StoreKind::Keychain => "Keychain",
        contract::StoreKind::SecretService => "Secret Service",
        contract::StoreKind::PrivateFile => "private file",
    }
}
fn connection_data(connection: &SavedConnection) -> contract::SavedMachine {
    contract::SavedMachine {
        name: connection.name.clone(),
        route: format!("id:{}", hex(&connection.route)),
        id: hex(&connection.paired.pin.core),
        endpoint: connection.endpoint.clone(),
        fingerprint: connection.paired.pin.fingerprint(),
        store: store_kind(connection.credential_store),
    }
}
fn pending_warning() -> Warning {
    Warning::new(WarningCode::UnpairPending, WarningDetails::None)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod native_tests;
