//! Workspace edits recorded in a fixture client's existing journal.
use spaceterm_core::{
    CoreError, MachineConnection,
    connection::link::CoreLink,
    hierarchy::{Mutation, RetainedOutcome},
};
use std::error::Error;

/// Keeps an uncertain original in this client's existing journal until its exact outcome settles.
pub fn journaled_mutation(
    core: &MachineConnection,
    link: &CoreLink,
    mutation: Mutation,
) -> Result<RetainedOutcome, Box<dyn Error>> {
    let mut journal = core.operation_journal()?;
    if journal.pending().is_some() {
        return Err("fixture client has an unresolved original; refusing new work".into());
    }
    let (_, sequence) = super::support::inventory(link)?;
    journal.submit(sequence, mutation.clone())?;
    let result = super::support::mutate(link, sequence, mutation.clone())?;
    if result.sequence != sequence || result.mutation != mutation {
        return Err("fixture original identity changed".into());
    }
    journal.retire(result.clone())?;
    link.acknowledge(sequence).map_err(CoreError::from)?;
    Ok(result)
}
