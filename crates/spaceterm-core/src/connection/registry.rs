//! Live paired connections, so revocation reaches them at once.
//!
//! The host's direct-network state owns one registry and changes it under its own lock. Every
//! paired connection registers after admission and unregisters when it ends. Revoking a pairing,
//! disabling direct access and an uncertain commit each cut the affected connections off, as
//! ADR 0038 requires: the registry stops the transport, then empties the outbox, which also makes
//! the connection stop dispatching. The I/O thread then closes the carrier with the reason. A
//! service-lane connection has no outbox: stopping its transport alone ends it.
use super::outbox::Outbox;
use super::service::Pairing;
use crate::direct::PairingId;

/// Ends a connection from another thread and wakes its I/O thread.
pub trait Sever: Send + Sync {
    /// Stops the connection from receiving. What it already holds still leaves.
    fn sever(&self);
    /// Stops the connection from receiving and sending. Nothing it holds leaves any more but its
    /// close.
    fn cut_off(&self);
}

struct Entry {
    connection: [u8; 32],
    /// The connection's effective Client Identity: the pairing's own or one of its agents'.
    client: [u8; 32],
    pairing: Pairing,
    /// The server address the connection reached, when the system reported it.
    route: Option<std::net::SocketAddr>,
    outbox: Option<Outbox>,
    sever: Box<dyn Sever>,
}

#[derive(Default)]
pub struct PairedConnections {
    entries: Vec<Entry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("paired connections reached capacity")]
pub struct Full;

/// The most paired connections one server holds at once.
pub const MAX_PAIRED_CONNECTIONS: usize = 64;

impl PairedConnections {
    pub fn register(
        &mut self,
        connection: [u8; 32],
        client: [u8; 32],
        pairing: Pairing,
        route: Option<std::net::SocketAddr>,
        outbox: Option<Outbox>,
        sever: Box<dyn Sever>,
    ) -> Result<(), Full> {
        if self.entries.len() >= MAX_PAIRED_CONNECTIONS {
            return Err(Full);
        }
        self.entries.push(Entry {
            connection,
            client,
            pairing,
            route,
            outbox,
            sever,
        });
        Ok(())
    }

    pub fn unregister(&mut self, connection: [u8; 32]) {
        self.entries.retain(|entry| entry.connection != connection);
    }

    /// The pairing and route of every live connection of listener `generation`.
    pub fn routes(
        &self,
        generation: [u8; 32],
    ) -> impl Iterator<Item = (PairingId, Option<std::net::SocketAddr>)> + '_ {
        self.entries
            .iter()
            .filter(move |entry| entry.pairing.generation == generation)
            .map(|entry| (entry.pairing.pairing, entry.route))
    }

    /// Whether a live connection admitted as `client`.
    pub fn serves(&self, client: [u8; 32]) -> bool {
        self.entries.iter().any(|entry| entry.client == client)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Ends every connection of a revoked pairing.
    pub fn revoke(&mut self, pairing: PairingId) {
        self.end(|entry| entry.pairing.pairing == pairing);
    }

    /// Ends every connection admitted before the current listener generation, after direct access
    /// is disabled or a commit becomes uncertain.
    pub fn retire_generation(&mut self, current: [u8; 32]) {
        self.end(|entry| entry.pairing.generation != current);
    }

    /// Ends every paired connection.
    pub fn end_all(&mut self) {
        self.end(|_| true);
    }

    fn end(&mut self, matches: impl Fn(&Entry) -> bool) {
        self.entries.retain(|entry| {
            if !matches(entry) {
                return true;
            }
            entry.sever.cut_off();
            if let Some(outbox) = &entry.outbox {
                outbox.revoke();
            }
            false
        });
    }
}

impl Sever for spaceterm_client::connection::quic::QuicSever {
    fn sever(&self) {
        self.sever();
    }
    fn cut_off(&self) {
        self.cut_off();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Count(Arc<AtomicUsize>);
    impl Sever for Count {
        fn sever(&self) {
            panic!("what the connection still holds would leave");
        }
        fn cut_off(&self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn revocation_and_retired_generations_end_only_their_connections() {
        let severed = Arc::new(AtomicUsize::new(0));
        let mut registry = PairedConnections::default();
        let outboxes: Vec<_> = (0..3).map(|_| Outbox::new(Arc::new(|| {}))).collect();
        let pairings = [([1; 32], [7; 32]), ([2; 32], [7; 32]), ([2; 32], [8; 32])];
        for (index, (pairing, generation)) in pairings.into_iter().enumerate() {
            registry
                .register(
                    [index as u8; 32],
                    [index as u8; 32],
                    Pairing {
                        pairing,
                        generation,
                    },
                    None,
                    Some(outboxes[index].clone()),
                    Box::new(Count(Arc::clone(&severed))),
                )
                .unwrap();
        }
        registry.retire_generation([8; 32]);
        assert_eq!(registry.len(), 1);
        assert!(outboxes[0].is_closing() && outboxes[1].is_closing());
        assert!(!outboxes[2].is_closing());
        registry.revoke([2; 32]);
        assert!(registry.is_empty() && outboxes[2].is_closing());
        assert_eq!(severed.load(Ordering::Relaxed), 3);
    }
}
