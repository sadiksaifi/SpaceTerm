//! Real-host two-client check. Admission uses owning-account authority without client credentials.
#[path = "support/lifecycle.rs"]
mod lifecycle;
#[expect(
    dead_code,
    reason = "the sharing check uses only Pane claims and terminal helpers"
)]
mod support;
#[path = "support/workspace.rs"]
mod workspace;
use spaceterm_core::hierarchy::{CreateControl, Mutation, Outcome};
use spaceterm_core::{MachineConnection, pane::*};
use std::error::Error;
use support::Claimed;

fn size(columns: u16) -> PaneSize {
    PaneSize {
        columns,
        ..lifecycle::size()
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let major = spaceterm_core::protocol::MAJOR;
    let first = MachineConnection::for_development_client("sharing-first")?;
    let second = MachineConnection::for_development_client("sharing-second")?;
    lifecycle::require_idle(&first)?;
    first.setup()?;
    second.setup()?;
    let mut core = lifecycle::Core::start()?;
    let a = lifecycle::connect(&first)?;
    let (_, sequence) = support::inventory(&a)?;
    let created = support::mutate(
        &a,
        sequence,
        Mutation::CreateWorkspace {
            name: "Pane sharing check".into(),
            directory: None,
            group: None,
            control: CreateControl::Creator,
        },
    )?;
    let Outcome::Accepted { target: workspace } = created.outcome else {
        return Err("creation refused".into());
    };
    let mut cleanup = workspace::Workspace::track(&first, &a, workspace)?;
    let pane = cleanup.pane;
    let Claimed::Attached(desk) = support::select(&a, pane, true, size(80))? else {
        return Err("new Pane was not attached".into());
    };
    desk.command("stty -echo; printf '\\033[2J\\033[HSTARTED\\n'; sleep 2; printf 'CONTINUED\\n'")?;
    desk.await_output("STARTED")?;

    // The second client's passive selection binds the running Session at its own size, which
    // the Session takes only once that client uses it.
    let b = support::connect(&second)?;
    let Claimed::Attached(laptop) = support::select(&b, pane, false, size(90))? else {
        return Err("the second client did not bind the running Pane".into());
    };
    assert_eq!(desk.lease().session, laptop.lease().session);
    assert_ne!(desk.lease().control, laptop.lease().control);
    laptop.await_output("CONTINUED")?;
    desk.await_output("CONTINUED")?;

    // Typing makes the second client Active, so the Session takes its size.
    laptop.command("stty size")?;
    laptop.await_output("24 90")?;
    println!("sharing-second typed in the shared Pane and sized it to 90 columns.");

    // The first client never lost its channel, and typing takes the Pane back at its size.
    desk.command("printf 'BACK%s\\n' HOME; stty size")?;
    desk.await_output("BACKHOME")?;
    desk.await_output("24 80")?;
    laptop.await_output("BACKHOME")?;
    println!("sharing-first typed again and sized the Pane back to 80 columns.");

    // Only the Active Client closes its Pane directly; the desk typed last.
    drop(laptop);
    desk.close()?;
    cleanup.cleanup()?;
    support::done(&b, spaceterm_core::protocol::Operation::Shutdown)?;
    let _ = core.kill();
    println!(
        "Protocol {major}: two account-local clients shared one running Session, both presented its output, and each one's input sized it to that client."
    );
    Ok(())
}
