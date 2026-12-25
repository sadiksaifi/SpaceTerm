//! One shared edit writer per presented server, for the Workspace Window and server Settings.
use crate::{
    machine_connection::MachineConnection,
    terminal::{
        core_session::{ControlRoute, PaneControlRegistry},
        workspace_client::WorkspaceClient,
    },
    ui::workspaces::{UnavailableEdits, WorkspaceEditSource, WorkspaceEdits},
};
use gpui::{App, AppContext as _, Global, Task};
use spaceterm_core::{
    machine::{MachineFacts, MachineFactsUnavailable},
    protocol::{Operation, ReplyBody},
};
use std::{rc::Rc, sync::Arc};

pub(crate) trait MachineReads: Send + Sync {
    fn machine_facts(&self) -> Result<MachineFacts, MachineFactsUnavailable>;
}

impl MachineReads for MachineConnection {
    fn machine_facts(&self) -> Result<MachineFacts, MachineFactsUnavailable> {
        let link = self.link().map_err(|_| MachineFactsUnavailable)?;
        let pending = link
            .request(Operation::MachineFacts)
            .map_err(|_| MachineFactsUnavailable)?;
        match pending.wait_for(std::time::Duration::from_secs(30)) {
            Some(Ok(ReplyBody::MachineFacts(result))) => result,
            Some(_) => Err(MachineFactsUnavailable),
            None => {
                pending.cancel();
                Err(MachineFactsUnavailable)
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct Client {
    pub(crate) core: MachineConnection,
    /// Pane control sequencing outlives every window, like this client's connection.
    pub(crate) controls: std::sync::Arc<crate::terminal::core_session::PaneControls>,
    pub(crate) source: WorkspaceEditSource,
    edits: Rc<dyn WorkspaceEdits>,
    reads: Arc<dyn MachineReads>,
}
impl Global for Client {}

/// One edit source per paired route, which Settings and every Workspace Window share across the
/// route's connections. An answer one of them holds is then never presented by another.
#[derive(Default)]
struct DirectSources(
    std::collections::HashMap<crate::direct_connections::DirectRouteId, WorkspaceEditSource>,
);
impl Global for DirectSources {}

/// The transport of `route` without a connection. It records presentations in the route's own
/// client storage, or keeps them in the application's retries until it can.
pub(crate) fn disconnected_transport(
    route: crate::direct_connections::DirectRouteId,
    cx: &mut App,
) -> Rc<dyn Fn() -> UnavailableEdits> {
    let storage =
        crate::ui::direct_machines::installed(cx).and_then(|direct| direct.storage(&route));
    let retries = cx
        .default_global::<crate::ui::workspaces::PresentationRetries>()
        .clone();
    Rc::new(move || match &storage {
        Some(storage) => UnavailableEdits::recording(
            route,
            Arc::new(storage.clone()) as Arc<dyn crate::ui::workspaces::PresentationRecord>,
            retries.clone(),
        ),
        None => UnavailableEdits::default(),
    })
}

/// The presented paired servers' writers, by route.
#[derive(Default)]
struct DirectClients(std::collections::HashMap<crate::direct_connections::DirectRouteId, Client>);
impl Global for DirectClients {}

/// Withdrawal drops presentation writers, while original Pane starts retain their controls.
#[derive(Default)]
struct RetainedPaneControls(PaneControlRegistry);
impl Global for RetainedPaneControls {}

impl Client {
    pub(crate) fn get(cx: &mut App) -> Option<Self> {
        if let Some(client) = cx.try_global::<Self>() {
            return Some(client.clone());
        }
        let core = MachineConnection::for_identity(
            crate::application_identity::ApplicationIdentity::current().directory_name(),
        )
        .ok()?;
        let controls = std::sync::Arc::<crate::terminal::core_session::PaneControls>::default();
        let edits = Rc::new(WorkspaceClient::new(
            core.clone(),
            std::sync::Arc::clone(&controls),
        ));
        let client = Self {
            reads: Arc::new(core.clone()),
            core,
            controls,
            source: WorkspaceEditSource::new(edits.clone()),
            edits,
        };
        cx.set_global(client.clone());
        Some(client)
    }
    /// The edit writer for a connected paired server, created once per connection so the
    /// Workspace Window and Settings share its sequence and Pane control. A writer kept for an
    /// earlier connection is replaced; its validated original Pane controls remain.
    pub(crate) fn for_direct(
        route: crate::direct_connections::DirectRouteId,
        core: MachineConnection,
        cx: &mut App,
    ) -> Self {
        if let Some(client) = Self::direct(&route, cx)
            .filter(|client| client.core.same_handle(&core))
            .filter(|client| client.controls.admission().is_ok() || core.client_scope().is_err())
        {
            return client;
        }
        let controls = cx
            .default_global::<RetainedPaneControls>()
            .0
            .controls(ControlRoute::Direct(route), core.client_scope());
        let edits = Rc::new(WorkspaceClient::new(
            core.clone(),
            std::sync::Arc::clone(&controls),
        ));
        // Presentations the route's journal refused while it had no connection are recorded by
        // this connection's edit loop, which holds that journal now.
        if let Some(waiting) = cx
            .try_global::<crate::ui::workspaces::PresentationRetries>()
            .and_then(|retries| retries.take(&route))
        {
            for sequence in waiting.sequences {
                edits.presented(sequence);
            }
            if waiting.forgotten != 0 {
                edits.forgotten_presented(waiting.forgotten);
            }
        }
        let source = Self::route_source(route, cx);
        source.replace_transport(edits.clone());
        let client = Self {
            reads: Arc::new(core.clone()),
            core,
            controls,
            source,
            edits,
        };
        cx.default_global::<DirectClients>()
            .0
            .insert(route, client.clone());
        client
    }
    /// The writer for the server the desktop's direct registry presents for `route`, or the last
    /// one kept for it.
    pub(crate) fn presented_direct(
        route: &crate::direct_connections::DirectRouteId,
        cx: &mut App,
    ) -> Option<Self> {
        match crate::ui::direct_machines::installed(cx).and_then(|direct| direct.core(route)) {
            Some(core) => Some(Self::for_direct(*route, core, cx)),
            None => Self::direct(route, cx),
        }
    }
    /// The edit writer kept for a paired route, if any.
    pub(crate) fn direct(
        route: &crate::direct_connections::DirectRouteId,
        cx: &App,
    ) -> Option<Self> {
        cx.try_global::<DirectClients>()
            .and_then(|clients| clients.0.get(route).cloned())
    }
    /// The connection's own transport, which a Workspace Window's presentation submits through.
    pub(crate) fn transport(&self) -> Rc<dyn WorkspaceEdits> {
        Rc::clone(&self.edits)
    }
    /// The edit source of `route`, which Settings and every Workspace Window share, so they
    /// queue edits in one order and hold each unseen answer in one place. It follows the
    /// route's connection, and outlives its connections and windows.
    pub(crate) fn route_source(
        route: crate::direct_connections::DirectRouteId,
        cx: &mut App,
    ) -> WorkspaceEditSource {
        if let Some(source) = cx
            .try_global::<DirectSources>()
            .and_then(|sources| sources.0.get(&route))
        {
            return source.clone();
        }
        let source = WorkspaceEditSource::new(Rc::new(disconnected_transport(route, cx)()));
        cx.default_global::<DirectSources>()
            .0
            .insert(route, source.clone());
        source
    }
    /// Drops a withdrawn paired server's writer. The route's source stops using it.
    pub(crate) fn forget_direct(route: &crate::direct_connections::DirectRouteId, cx: &mut App) {
        if cx.has_global::<DirectClients>() {
            cx.global_mut::<DirectClients>().0.remove(route);
        }
        if let Some(source) = cx
            .try_global::<DirectSources>()
            .and_then(|sources| sources.0.get(route))
            .cloned()
        {
            source.replace_transport(Rc::new(disconnected_transport(*route, cx)()));
        }
    }
    pub(crate) fn availability(&self) -> (bool, bool) {
        self.edits.availability()
    }
    pub(crate) fn machine_facts(
        &self,
        cx: &mut App,
    ) -> Task<Result<MachineFacts, MachineFactsUnavailable>> {
        let reads = Arc::clone(&self.reads);
        cx.background_spawn(async move { reads.machine_facts() })
    }
}

/// Writers whose answers a test scripts, standing in for a server's connection.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::ui::workspaces::testing::ScriptedEdits;
    pub(crate) struct ScriptedReads;

    impl ScriptedReads {
        pub(crate) fn new() -> Arc<Self> {
            Arc::new(Self)
        }
    }

    impl MachineReads for ScriptedReads {
        fn machine_facts(&self) -> Result<MachineFacts, MachineFactsUnavailable> {
            Err(MachineFactsUnavailable)
        }
    }

    /// Registers this computer's server writer, as the Workspace Window does when it presents
    /// the account-local server.
    pub(crate) fn present_local(edits: Rc<ScriptedEdits>, reads: Arc<ScriptedReads>, cx: &mut App) {
        let client = Client {
            core: MachineConnection::for_identity("spaceterm-development")
                .expect("the development identity resolves"),
            controls: Arc::default(),
            source: WorkspaceEditSource::new(edits.clone()),
            edits,
            reads,
        };
        cx.set_global(client);
    }

    /// Forgets every paired route's writer and source, as a relaunched process starts.
    pub(crate) fn forget_routes(cx: &mut App) {
        if cx.has_global::<DirectSources>() {
            cx.remove_global::<DirectSources>();
        }
        if cx.has_global::<DirectClients>() {
            cx.remove_global::<DirectClients>();
        }
    }

    /// Registers a presented paired server's writer, as the Workspace Window does when it
    /// presents that server.
    pub(crate) fn present_direct(
        route: crate::direct_connections::DirectRouteId,
        edits: Rc<ScriptedEdits>,
        reads: Arc<ScriptedReads>,
        cx: &mut App,
    ) {
        // The writer wraps the server the registry presents, as a real presentation's does.
        let core = crate::ui::direct_machines::installed(cx)
            .and_then(|direct| direct.core(&route))
            .unwrap_or_else(|| {
                MachineConnection::for_identity("spaceterm-development")
                    .expect("the development identity resolves")
            });
        let source = Client::route_source(route, cx);
        source.replace_transport(edits.clone());
        let client = Client {
            core,
            controls: Arc::default(),
            source,
            edits,
            reads,
        };
        cx.default_global::<DirectClients>().0.insert(route, client);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::workspaces::testing::ScriptedEdits;
    use testing::{ScriptedReads, forget_routes, present_local};

    /// A new connection to the same paired server gets its own writer, so edits never travel
    /// through an earlier connection's.
    #[gpui::test]
    fn a_later_connection_to_one_route_never_reuses_the_earlier_writer(
        cx: &mut gpui::TestAppContext,
    ) {
        let route = [7; 32];
        let first = MachineConnection::for_identity("spaceterm-development").unwrap();
        let later = MachineConnection::for_identity("spaceterm-development").unwrap();
        cx.update(|cx| {
            present_local(Rc::new(ScriptedEdits::new(None)), ScriptedReads::new(), cx);
            let local = Client::get(cx).unwrap();
            let original = Client::for_direct(route, first.clone(), cx);
            let again = Client::for_direct(route, first.clone(), cx);
            assert!(
                Arc::ptr_eq(&original.controls, &again.controls),
                "one connection keeps one writer"
            );
            let replaced = Client::for_direct(route, later, cx);
            assert!(
                !Rc::ptr_eq(&original.edits, &replaced.edits),
                "a new connection gets a new presentation writer"
            );
            assert!(Arc::ptr_eq(
                &Client::direct(&route, cx).unwrap().controls,
                &replaced.controls
            ));

            forget_routes(cx);
            assert!(Client::direct(&route, cx).is_none());
            assert!(Client::get(cx).unwrap().core.same_handle(&local.core));
        });
    }
}
