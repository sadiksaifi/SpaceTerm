//! Pushes Workspace Inventory to every connection and answers shared edits after the revision
//! that holds their outcome.
//!
//! An edit commits under the lock and stages the inventory that holds it. Its reply waits on the
//! sync worker until that revision is retained. The write that retains it pushes the inventory
//! first, so the lock is never held for a sync, no client sees organization the server could
//! lose, and the reply follows the revision that holds its outcome.
use super::*;
use spaceterm_core::connection::outbox::Outbox;
use spaceterm_core::connection::service::Dispatch;
use spaceterm_core::protocol::ReplyBody;

impl WorkspaceHost {
    /// Starts pushing inventory to a connection, beginning with the current revision.
    pub(super) fn subscribe(&mut self, device: Id, connection: Id, outbox: Outbox) {
        self.publication.subscribe(device, connection, outbox);
        self.reconcile_close_activity_demand();
        self.publish();
    }

    /// Forgets a closed connection and the replies it can no longer receive.
    pub(super) fn unsubscribe(&mut self, connection: Id) {
        self.publication.unsubscribe(connection);
        self.reconcile_close_activity_demand();
    }

    fn reconcile_close_activity_demand(&mut self) {
        let enabled = self.publication.wants_pane_activity();
        if self.prototype.close_activity_demand == enabled {
            return;
        }
        self.prototype.set_close_activity_demand(enabled);
        for host in self.panes.values_mut() {
            host.set_close_activity_demand(enabled);
        }
    }

    /// Stages the current inventory for every connection that has not received it. It is pushed
    /// once the newest revision is retained, and a newer revision replaces one a connection has
    /// not written yet.
    pub(super) fn publish(&mut self) {
        let devices = self.publication.devices();
        if devices.is_empty() {
            return;
        }
        let staged = publication::Staged {
            revision: self.latest(),
            inventory: self.inventory(),
            sequences: devices
                .into_iter()
                .map(|device| (device, self.state.next_sequence(device)))
                .collect(),
        };
        self.publication.stage(staged, self.journal.as_deref());
    }

    /// Validates and commits an edit, or with `None` resolves a recorded one, pushes the
    /// revision that holds its outcome, and replies once that revision is retained.
    pub(super) fn edit(
        &mut self,
        device: Id,
        sequence: u64,
        mutation: Option<Mutation>,
    ) -> Dispatch {
        let answer = self.ready().and_then(|()| match mutation {
            Some(mutation) => self.mutate(device, sequence, mutation),
            None => self.resolve(device, sequence),
        });
        self.publish();
        match answer {
            Ok(Answer { outcome, revision }) => {
                let journal = self.journal.clone();
                Dispatch::After(Box::new(move || {
                    if let (Some(journal), Some(revision)) = (journal, revision) {
                        journal
                            .sync(revision)
                            .map_err(|_| Refusal::StorageUnavailable)?;
                    }
                    Ok(ReplyBody::Outcome(*outcome))
                }))
            }
            Err(refusal) => Dispatch::reply(Err(refusal)),
        }
    }

    /// Retires a delivered outcome. Nothing replies, so a refusal is dropped.
    pub(super) fn acknowledged(&mut self, device: Id, sequence: u64) {
        let _ = self
            .ready()
            .and_then(|()| self.retire_outcome(device, sequence));
    }
}
