//! Owning-server reads. No operation here grants local file authority or Pane control.
use crate::{
    contract::*,
    list::PaneFacts,
    scope::{Resolved, Snapshot},
};
use spaceterm_core::{
    connection::link::CoreLink,
    hierarchy::Inventory,
    machine::MachineFacts,
    pane::directories,
    protocol::{Operation, ReplyBody},
};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

pub trait Read {
    fn inventory(&mut self) -> Result<Inventory, Failure>;
    fn home(&mut self) -> Result<PathBuf, Failure>;
    fn machine_facts(&mut self) -> Result<MachineFacts, Failure>;
    fn panes(&mut self, snapshot: &Snapshot, target: &Resolved) -> Result<Vec<PaneFacts>, Failure>;
}

pub struct Connected {
    pub link: CoreLink,
    pub deadline: Instant,
}

impl Connected {
    fn request(&self, operation: Operation) -> Result<ReplyBody, Failure> {
        let request = self
            .link
            .request(operation)
            .map_err(|e| from_core_error(e.into()))?;
        match request.wait_for(self.deadline.saturating_duration_since(Instant::now())) {
            Some(reply) => reply.map_err(|e| from_core_error(e.into())),
            None => {
                request.cancel();
                Err(Failure::new(Code::Timeout))
            }
        }
    }
}

impl Read for Connected {
    fn inventory(&mut self) -> Result<Inventory, Failure> {
        loop {
            if let Some((_, revision)) = self.link.inventory() {
                return Ok(revision.inventory.clone());
            }
            if let spaceterm_core::connection::link::Health::Closed(error) = self.link.health() {
                return Err(from_core_error(error.into()));
            }
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Failure::new(Code::Timeout));
            }
            std::thread::sleep(remaining.min(Duration::from_millis(5)));
        }
    }

    fn home(&mut self) -> Result<PathBuf, Failure> {
        match self.request(Operation::DirectoryRead(directories::Operation::Home))? {
            ReplyBody::Directory(Ok(directories::Value::Directory(path))) => Ok(path),
            ReplyBody::Directory(Err(_)) => Err(Failure::new(Code::DirectoryUnavailable)),
            _ => Err(Failure::new(Code::ProtocolError)),
        }
    }

    fn machine_facts(&mut self) -> Result<MachineFacts, Failure> {
        match self.request(Operation::MachineFacts)? {
            ReplyBody::MachineFacts(Ok(reply)) => Ok(reply),
            ReplyBody::MachineFacts(Err(_)) => Err(Failure::new(Code::MachineFactsUnavailable)),
            _ => Err(Failure::new(Code::ProtocolError)),
        }
    }

    fn panes(&mut self, snapshot: &Snapshot, target: &Resolved) -> Result<Vec<PaneFacts>, Failure> {
        crate::list::collect(snapshot, target, &self.link, self.deadline)
    }
}
