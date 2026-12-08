//! The server's half of one admitted connection: protocol rules that need no `PaneService`.
//!
//! The I/O thread passes each received frame to [`AdmittedConnection::receive`]. It handles
//! continuation frames, bounds, request ids, channel and serial order, frame and semantic
//! acknowledgements, pings, the account-administration refusal for paired peers, and
//! `Operation::Direct`, which it hands to the host's [`DirectManagement`] on the sync worker, and
//! `Operation::Transfer`, which it hands to the host's Transfers. What remains is an [`Inbound`]
//! message for the service. The I/O thread locks the service, calls
//! [`AdmittedConnection::dispatch`], and unlocks it. `Dispatch::After` work is submitted to the
//! sync worker inside `dispatch`, under the lock, so syncs keep lock order. The I/O thread never
//! runs sync or deferred work.
use super::health::{Check, Death, Liveness};
use super::outbox::{Outbox, OutboxError};
use super::service::{DirectManagement, Dispatch, PaneService, Peer};
use super::sync::SyncWorker;
use crate::protocol::frame::Assembler;
use crate::protocol::{
    Channel, ClaimReply, ClientMessage, EffectDone, Fatal, Input, ObserveReply, Operation,
    RawFrame, Refusal, ReplyBody, Request, RequestId, View, limits,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

/// A client message the service handles.
#[derive(Debug)]
pub enum Inbound {
    /// Never `Operation::Direct` or `Operation::Transfer`.
    Request(Box<Request>),
    Input(Input),
    View(View),
    EffectDone(EffectDone),
    Acknowledge {
        sequence: u64,
    },
    Cancel {
        id: RequestId,
    },
}

pub struct AdmittedConnection {
    peer: Peer,
    outbox: Outbox,
    sync: SyncWorker,
    direct: Option<Arc<dyn DirectManagement>>,
    assembler: Assembler,
    highest_channel: u32,
    /// The last Input serial of each claimed channel that is not yet closed.
    serials: BTreeMap<Channel, u32>,
    liveness: Liveness,
    /// The host's Transfers, on a connection whose work version carries them.
    transfers: Option<crate::transfer::ConnectionTransfers>,
}

impl AdmittedConnection {
    /// `direct` is `None` on a host without direct-network state, which refuses `Direct` as
    /// `StorageUnavailable`.
    pub fn new(
        peer: Peer,
        outbox: Outbox,
        sync: SyncWorker,
        direct: Option<Arc<dyn DirectManagement>>,
        now: Instant,
    ) -> Self {
        Self {
            peer,
            outbox,
            sync,
            direct,
            assembler: Assembler::default(),
            highest_channel: 0,
            serials: BTreeMap::new(),
            liveness: Liveness::new(now),
            transfers: None,
        }
    }

    /// Answers this connection's Transfer requests from `transfers`. Without it they are
    /// answered as unavailable.
    pub(crate) fn with_transfers(
        mut self,
        transfers: crate::transfer::ConnectionTransfers,
    ) -> Self {
        self.transfers = Some(transfers);
        self
    }

    /// The connection's Transfers, whose data streams the I/O thread pumps.
    pub(crate) fn transfers(&self) -> Option<&crate::transfer::ConnectionTransfers> {
        self.transfers.as_ref()
    }

    /// File bytes arrived on a data stream, which shows the client alive as a frame does, so
    /// a ping that waits behind a large upload never reads as a dead client.
    pub(crate) fn received_data(&mut self, now: Instant) {
        self.liveness.received(now);
    }

    pub fn peer(&self) -> &Peer {
        &self.peer
    }

    pub fn outbox(&self) -> &Outbox {
        &self.outbox
    }

    /// Applies one received frame. An error ends the connection with `Goodbye(error)`. After a
    /// goodbye was queued, for example by revocation, received messages are ignored.
    pub fn receive(&mut self, frame: RawFrame, now: Instant) -> Result<Option<Inbound>, Fatal> {
        self.liveness.received(now);
        let Some(message) = self.assembler.client(frame)? else {
            return Ok(None);
        };
        if self.outbox.is_closing() {
            return Ok(None);
        }
        for channel in self.outbox.take_closed() {
            self.serials.remove(&channel);
        }
        Ok(match message {
            ClientMessage::Request(request) => {
                // The selected minor lacks it, so to this connection it is an unknown variant.
                if !request.operation.supported_at(self.outbox.work()) {
                    return Err(Fatal::ProtocolViolation);
                }
                self.outbox.begin(request.id)?;
                let close_uses_correct_operation = match &request.operation {
                    Operation::CloseIfIdle { confirmation, .. } => confirmation.is_close_if_idle(),
                    Operation::Mutate { mutation, .. } => !mutation.is_close_if_idle(),
                    _ => true,
                };
                if !close_uses_correct_operation {
                    self.outbox.reply(request.id, Err(Refusal::Unsupported))?;
                    return Ok(None);
                }
                if let Some(channel) = introduced(&request.operation) {
                    if channel.0 <= self.highest_channel {
                        return Err(Fatal::ProtocolViolation);
                    }
                    self.highest_channel = channel.0;
                    // Too many open channels refuse this claim only; every other channel of the
                    // connection keeps working.
                    if self.serials.len() >= limits::MAX_CHANNELS {
                        self.outbox.reply(request.id, Err(Refusal::Capacity))?;
                        return Ok(None);
                    }
                    self.serials.insert(channel, 0);
                }
                if self.peer.paired() && administration(&request.operation) {
                    self.outbox.reply(request.id, Err(Refusal::Unsupported))?;
                    return Ok(None);
                }
                let Request { id, operation } = *request;
                match operation {
                    Operation::Direct(management) => {
                        self.direct(id, management)?;
                        None
                    }
                    Operation::Transfer(transfer) => {
                        self.transfer(id, transfer)?;
                        None
                    }
                    operation => Some(Inbound::Request(Box::new(Request { id, operation }))),
                }
            }
            ClientMessage::Input(input) => {
                self.claimed(input.channel)?;
                if let Some(last) = self.serials.get_mut(&input.channel) {
                    if Some(input.serial) != last.checked_add(1) {
                        return Err(Fatal::ProtocolViolation);
                    }
                    *last = input.serial;
                }
                Some(Inbound::Input(input))
            }
            ClientMessage::FrameAck(ack) => {
                self.claimed(ack.channel)?;
                self.outbox.acknowledge(ack.channel, ack.frame)?;
                None
            }
            ClientMessage::AccessibilityAck(ack) => {
                self.claimed(ack.channel)?;
                self.outbox.acknowledge_semantics(
                    ack.channel,
                    ack.demand_generation,
                    ack.revision,
                )?;
                None
            }
            ClientMessage::View(view) => {
                self.claimed(view.channel)?;
                self.outbox.view(view.channel, view.visible);
                Some(Inbound::View(view))
            }
            ClientMessage::EffectDone(done) => {
                self.claimed(done.channel)?;
                Some(Inbound::EffectDone(done))
            }
            ClientMessage::Acknowledge(acknowledge) => Some(Inbound::Acknowledge {
                sequence: acknowledge.sequence,
            }),
            ClientMessage::Cancel(cancel) => Some(Inbound::Cancel { id: cancel.id }),
            ClientMessage::Ping(ping) => {
                self.outbox.pong(ping.nonce)?;
                None
            }
            ClientMessage::Pong(_) => None,
        })
    }

    fn direct(
        &self,
        id: RequestId,
        management: crate::direct::Management,
    ) -> Result<(), OutboxError> {
        let Some(handler) = self.direct.clone() else {
            return self.outbox.reply(
                id,
                Ok(ReplyBody::Direct(Err(
                    crate::direct::DirectError::StorageUnavailable,
                ))),
            );
        };
        let peer = self.peer;
        let outbox = self.outbox.clone();
        self.sync.reply(&self.outbox, id, move || {
            // A connection that ended or was revoked while this job waited has no authority
            // left. Its reply is never written.
            if outbox.is_closing() {
                return Err(Refusal::Stale);
            }
            Ok(ReplyBody::Direct(handler.manage(&peer, management)))
        })
    }

    /// Hands a Transfer request to the host's Transfers, which answer it now or later from a
    /// thread of their own. The I/O thread never waits for a filesystem.
    fn transfer(
        &self,
        id: RequestId,
        request: spaceterm_protocol::transfer::Request,
    ) -> Result<(), OutboxError> {
        let Some(transfers) = &self.transfers else {
            return self.outbox.reply(
                id,
                Ok(ReplyBody::Transfer(Err(
                    spaceterm_protocol::transfer::Error::Unavailable,
                ))),
            );
        };
        let outbox = self.outbox.clone();
        transfers.request(
            request,
            crate::transfer::Reply::new(move |result| {
                // A connection that ended meanwhile takes no reply. One too large for a reply
                // is refused as capacity, so its request still ends.
                let _ = outbox.reply_or_refuse(id, Ok(ReplyBody::Transfer(result)));
            }),
        );
        Ok(())
    }

    /// Channel messages may name only channels a `Claim` already introduced.
    fn claimed(&self, channel: Channel) -> Result<(), Fatal> {
        if channel.0 == 0 || channel.0 > self.highest_channel {
            return Err(Fatal::ProtocolViolation);
        }
        Ok(())
    }

    /// Calls the service while the caller holds its lock. A message received before a revocation
    /// and dispatched after it is dropped: revocation queues the goodbye before it calls
    /// [`PaneService::revoked`], and this check runs under the same lock.
    pub fn dispatch(
        &mut self,
        inbound: Inbound,
        service: &mut dyn PaneService,
    ) -> Result<(), Fatal> {
        if self.outbox.is_closing() {
            return Ok(());
        }
        let peer = &self.peer;
        match inbound {
            Inbound::Request(request) => {
                let Request { id, operation } = *request;
                let introduced = introduced(&operation);
                match service.request(peer, id, operation) {
                    Dispatch::Reply(result) => {
                        if let Some(channel) = introduced
                            && !matches!(
                                *result,
                                Ok(ReplyBody::Claim(ClaimReply::Attached { .. })
                                    | ReplyBody::Observe(ObserveReply::Observing { .. }))
                            )
                        {
                            self.serials.remove(&channel);
                        }
                        self.outbox.reply_or_refuse(id, *result)?;
                    }
                    Dispatch::Deferred => {}
                    Dispatch::After(work) => self.sync.reply(&self.outbox, id, work)?,
                }
            }
            Inbound::Input(input) => service.input(peer, input),
            Inbound::View(view) => service.view(peer, view),
            Inbound::EffectDone(done) => service.effect_done(peer, done),
            Inbound::Acknowledge { sequence } => service.acknowledge(peer, sequence),
            Inbound::Cancel { id } => service.cancel(peer, id),
        }
        Ok(())
    }

    /// Records a write attempt; see [`Liveness::wrote`]. Also starts the acknowledgement timer of
    /// frames the outbox handed out.
    pub fn wrote(&mut self, now: Instant, progressed: bool, pending: bool) {
        if progressed {
            self.outbox.written(now);
        }
        self.liveness.wrote(now, progressed, pending);
    }

    /// Pings or ends the connection from traffic, and returns when to check again.
    pub fn check(&mut self, now: Instant) -> Result<Instant, Death> {
        match self.liveness.check(now, self.outbox.unacknowledged_since()) {
            Check::Live { next } => Ok(next),
            Check::Ping { nonce, next } => match self.outbox.ping(nonce) {
                Ok(()) | Err(OutboxError::Closed) => Ok(next),
                Err(_) => Err(Death::Stalled),
            },
            Check::Dead(death) => Err(death),
        }
    }
}

/// The channel a claim or an observation introduces.
fn introduced(operation: &Operation) -> Option<Channel> {
    match operation {
        Operation::Claim(claim) => Some(claim.channel),
        Operation::Observe { channel, .. } => Some(*channel),
        _ => None,
    }
}

fn administration(operation: &Operation) -> bool {
    matches!(
        operation,
        Operation::Shutdown
            | Operation::Sessions { .. }
            | Operation::Mutate {
                mutation: crate::hierarchy::Mutation::EndAllSessions { .. },
                ..
            }
    )
}
