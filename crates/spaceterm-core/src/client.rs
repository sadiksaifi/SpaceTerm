#[cfg(test)]
use crate::connection::link::LinkEvent;
use crate::connection::link::{CoreLink, LinkSink};
use crate::{
    AuthenticatedStatus, CoreError,
    host::{self, Paths},
    protocol,
    storage::Directory,
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, Weak};

/// The lock a paired route's client records are checked under.
const ROUTE_LOCK: &str = "route.lock";

/// Whether `value` is a `client.json` this build reads.
pub(crate) fn readable_identity(value: &serde_json::Value) -> bool {
    ClientIdentity::deserialize(value)
        .is_ok_and(|record| record.format == "account-local-1" && record.client != [0; 32])
}

/// Whether `value` is a `route.json` this build reads.
pub(crate) fn readable_route(value: &serde_json::Value) -> bool {
    DirectRecord::deserialize(value).is_ok_and(|record| record.version == 1)
}

/// A stable presentation identity. Possession grants no connection authority.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientIdentity {
    format: String,
    client: [u8; 32],
}

/// Opaque process-local identity for retaining client state across transport replacement.
/// It grants no connection authority and deliberately has no diagnostic or retained encoding.
#[derive(Clone, Eq, PartialEq, Hash)]
pub struct ClientScope {
    application: String,
    directory: std::path::PathBuf,
    account: String,
    core: [u8; 32],
    client: [u8; 32],
    authority: ClientAuthority,
}

#[derive(Clone, Eq, PartialEq, Hash)]
enum ClientAuthority {
    Local,
    Direct {
        pairing: [u8; 32],
        public_key: [u8; 32],
        certificate: [u8; 32],
    },
}

/// The attachment writers open in this process, by client directory.
static OPEN_ATTACHMENTS: Mutex<Vec<(std::path::PathBuf, crate::attachments::WeakAttachments)>> =
    Mutex::new(Vec::new());

/// The client account a paired route's presentation state belongs to.
fn direct_account(account: &str, route: &[u8; 32]) -> String {
    format!(
        "{account}-direct-{}",
        route.iter().map(|b| format!("{b:02x}")).collect::<String>()
    )
}

/// Clones retain the same client identity binding and its attachment writer.
#[derive(Default)]
struct ClientCache {
    attachments: std::sync::OnceLock<crate::attachments::Attachments>,
    scope: std::sync::OnceLock<ClientScope>,
}

/// Where a CLI connection goes.
#[allow(
    clippy::large_enum_variant,
    reason = "one route is built per command and moved into its connection"
)]
pub enum CliRoute {
    /// The server of this account on this machine, over account IPC.
    Local,
    /// A paired server over QUIC. `route` is the Saved Connection's route ID.
    Paired {
        route: [u8; 32],
        paired: crate::direct::PairedDevice,
        connector: Arc<dyn crate::direct::DirectConnector>,
    },
}

/// A CLI handle's identity on its route: the base identity, or an agent derived from it.
#[derive(Clone)]
struct CliIdentity {
    /// `cli/routes/<route>`, under `clients`.
    route: String,
    agent: Option<crate::protocol::AgentName>,
}

impl CliIdentity {
    fn new(route: Option<&[u8; 32]>, agent: Option<crate::protocol::AgentName>) -> Self {
        let route = route.map_or_else(
            || "local".to_owned(),
            |route| route.iter().map(|b| format!("{b:02x}")).collect(),
        );
        Self {
            route: format!("cli/routes/{route}"),
            agent,
        }
    }
    fn base_account(&self) -> String {
        format!("{}/base", self.route)
    }
    /// The identity's directory under `clients`.
    fn account(&self) -> String {
        match &self.agent {
            None => self.base_account(),
            Some(agent) => format!("{}/agents/{}", self.route, agent.as_str()),
        }
    }
}

/// Resolving this handle never reads or writes storage and never starts a process.
#[derive(Clone)]
pub struct MachineConnection {
    paths: Paths,
    identity: String,
    account: String,
    /// A named Development client's name, which its Client Name carries after the computer's.
    development: Option<String>,
    computer: std::sync::Arc<dyn crate::computer_name::ComputerName>,
    direct: Option<std::sync::Arc<DirectRoute>>,
    /// Present for a CLI handle, which keeps its state under `clients/cli`.
    cli: Option<Arc<CliIdentity>>,
    shared: std::sync::Arc<WorkConnection>,
    client_cache: std::sync::Arc<ClientCache>,
}

use spaceterm_client::{
    PairedMachine,
    work::{AdmittedWork, WorkConnection},
};

/// Native account context for the desktop's paired routes. Presentation handles own their
/// writers while in use. The context keeps only the account and its resolved directories.
pub struct PairedClients {
    base: std::sync::OnceLock<MachineConnection>,
    resolve_account: Box<dyn Fn() -> Result<MachineConnection, CoreError> + Send + Sync>,
}

impl PairedClients {
    pub(crate) fn new(
        resolve_account: impl Fn() -> Result<MachineConnection, CoreError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            base: std::sync::OnceLock::new(),
            resolve_account: Box::new(resolve_account),
        }
    }

    /// Resolves the account on a background thread before its paired registry resumes.
    /// A failed lookup leaves the context available for another attempt.
    pub fn prepare(&self) -> Result<(), CoreError> {
        if self.base.get().is_none() {
            let local = (self.resolve_account)()?;
            let _ = self.base.set(local);
        }
        Ok(())
    }

    pub(crate) fn account(&self) -> Result<&MachineConnection, CoreError> {
        self.base.get().ok_or(CoreError::StorageUnavailable)
    }

    /// Binds the portable route to the prepared native account without account lookup or I/O.
    pub fn bind(&self, machine: PairedMachine) -> Result<MachineConnection, CoreError> {
        self.account()?.clone().retain_paired(machine)
    }

    /// Opens a handle to retained state without opening a work or service lane.
    pub fn offline(
        &self,
        route: [u8; 32],
        paired: crate::direct::PairedDevice,
    ) -> Result<MachineConnection, CoreError> {
        struct Offline;
        impl crate::direct::DirectConnector for Offline {
            fn connect(
                &self,
            ) -> Result<crate::direct::DirectConnection, crate::direct::DirectError> {
                Err(crate::direct::DirectError::Transport)
            }
        }
        self.account()?
            .clone()
            .with_direct(route, paired, Arc::new(Offline))
    }

    pub(crate) fn remove_route(&self, route: &[u8; 32]) -> Result<(), CoreError> {
        let base = self.account()?;
        let path = base
            .paths
            .data
            .join("clients")
            .join(direct_account(&base.account, route));
        match Directory::open(&path, false) {
            Ok(directory) => crate::client_view::discard_inventory(&directory),
            Err(CoreError::NotSetUp) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

struct DirectRoute {
    id: [u8; 32],
    paired: crate::direct::PairedDevice,
    machine: PairedMachine,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectRecord {
    version: u8,
    paired: crate::direct::PairedDevice,
}

impl MachineConnection {
    /// Reads previously bound identity fences without storage, network or credential access.
    /// Local handles bind after successful protocol admission. Direct
    /// handles bind their explicit retained pairing at construction. Clones share the binding;
    /// a fresh handle must establish its own. Live admission still checks every transport.
    pub fn client_scope(&self) -> Result<ClientScope, CoreError> {
        self.client_cache
            .scope
            .get()
            .cloned()
            .ok_or(CoreError::AuthenticationRefused)
    }

    /// The server ID this handle admitted to, or bound to at construction for a paired route.
    /// It is a nonsecret fence.
    pub fn admitted_machine_id(&self) -> Result<[u8; 32], CoreError> {
        self.client_scope().map(|scope| scope.core)
    }

    /// The Client Identity the server admitted this handle as: for a CLI agent, the one derived
    /// from the base identity. It is a nonsecret fence that grants nothing.
    pub fn admitted_client_id(&self) -> Result<[u8; 32], CoreError> {
        self.client_scope().map(|scope| scope.client)
    }

    fn scope_for(&self, client: [u8; 32], core: [u8; 32]) -> ClientScope {
        ClientScope {
            application: self.identity.clone(),
            directory: self.paths.data.clone(),
            account: self.account.clone(),
            core,
            client,
            authority: if let Some(direct) = &self.direct {
                ClientAuthority::Direct {
                    pairing: direct.paired.pairing,
                    public_key: direct.paired.pin.public_key,
                    certificate: direct.paired.pin.certificate,
                }
            } else {
                ClientAuthority::Local
            },
        }
    }

    fn bind_scope(&self, scope: ClientScope) -> Result<(), CoreError> {
        let bound = self.client_cache.scope.get_or_init(|| scope.clone());
        if *bound != scope {
            // A handle never silently rebinds retained presentation state to another identity.
            return Err(CoreError::AuthenticationRefused);
        }
        Ok(())
    }

    fn client_directory(&self) -> Result<Directory, CoreError> {
        self.client_directory_until(None)?
            .ok_or(CoreError::StorageUnavailable)
    }
    /// This handle's client records. A paired route's records are checked against its pairing
    /// under the route's lock, waited for until `deadline` at most when there is one. `None` when
    /// another holder kept that lock past `deadline`.
    fn client_directory_until(
        &self,
        deadline: Option<std::time::Instant>,
    ) -> Result<Option<Directory>, CoreError> {
        let directory =
            Directory::open(&self.paths.data.join("clients").join(&self.account), true)?;
        if let Some(direct) = &self.direct {
            let _lock = match deadline {
                None => directory.lock(ROUTE_LOCK, false)?,
                Some(deadline) => match directory.wait_lock(
                    ROUTE_LOCK,
                    deadline.saturating_duration_since(std::time::Instant::now()),
                    None,
                )? {
                    crate::storage::LockWait::Locked(lock) => lock,
                    crate::storage::LockWait::Held | crate::storage::LockWait::Cancelled => {
                        return Ok(None);
                    }
                },
            };
            match directory.read_json::<DirectRecord>("route.json")? {
                Some(record) if record.version == 1 && record.paired == direct.paired => {}
                Some(_) => return Err(CoreError::AuthenticationRefused),
                None => directory.write_json(
                    c"route.json",
                    &DirectRecord {
                        version: 1,
                        paired: direct.paired.clone(),
                    },
                )?,
            }
        }
        Ok(Some(directory))
    }
    /// The Client Identity the server admits this handle as: an agent's is derived from the
    /// base one.
    fn client_id(&self) -> Result<[u8; 32], CoreError> {
        let base = self.base_client_id()?;
        Ok(self.effective_client(&base))
    }
    fn effective_client(&self, base: &[u8; 32]) -> [u8; 32] {
        match self.agent() {
            Some(agent) => agent.client(base),
            None => *base,
        }
    }
    /// How long admission waits for a service operation, such as a Restart or Update. A CLI
    /// handle never waits: its command shares the CLI state root, and the Core the operation
    /// starts may need that root alone to migrate it before it is ready.
    fn admission_wait(&self) -> std::time::Duration {
        if self.cli.is_some() {
            std::time::Duration::ZERO
        } else {
            crate::service::OPERATION_LIMIT
        }
    }
    /// The identity this handle presents in its Hello: the pairing's on a paired route, else
    /// the retained local one. A CLI agent shares its route's base identity.
    fn base_client_id(&self) -> Result<[u8; 32], CoreError> {
        if let Some(direct) = &self.direct {
            self.client_directory()?;
            return Ok(direct.paired.client);
        }
        let directory = match &self.cli {
            Some(cli) if cli.agent.is_some() => {
                self.client_directory()?;
                Directory::open(
                    &self.paths.data.join("clients").join(cli.base_account()),
                    true,
                )?
            }
            _ => self.client_directory()?,
        };
        let _lock = directory.lock("identity.lock", false)?;
        if let Some(record) = directory.read_json::<ClientIdentity>("client.json")? {
            if record.format != "account-local-1" || record.client == [0; 32] {
                return Err(CoreError::UnsafeStorage);
            }
            return Ok(record.client);
        }
        let client = protocol::random()?;
        directory.write_json(
            c"client.json",
            &ClientIdentity {
                format: "account-local-1".into(),
                client,
            },
        )?;
        Ok(client)
    }
    /// What other clients call this one while it controls a Pane.
    pub(crate) fn client_name(&self) -> crate::pane::control::ClientName {
        if let Some(cli) = &self.cli {
            return crate::pane::control::ClientName::for_cli(
                self.computer.computer_name().as_deref(),
                cli.agent.as_ref(),
            );
        }
        crate::pane::control::ClientName::for_computer(
            self.computer.computer_name().as_deref(),
            self.development.as_deref(),
        )
    }
    /// The server ID of the Core this handle names: a paired route's pinned one, or the one the
    /// account Core's storage holds. Reading it never connects, so a stopped Core has one too.
    pub fn machine_id(&self) -> Result<[u8; 32], CoreError> {
        if let Some(direct) = &self.direct {
            self.client_directory()?;
            return Ok(direct.paired.pin.core);
        }
        Ok(Directory::open(&self.paths.data, false)?.read()?.core)
    }
    /// Whether `other` is a clone of this handle rather than a separately created one, such as
    /// the handle a later connection to the same account creates.
    pub fn same_handle(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.shared, &other.shared)
    }

    /// One durable attachment writer shared by the inventory and all Pane subscriptions.
    /// Every handle to one client directory in this process shares it, so a route's
    /// presentation keeps its attachments while one connection replaces another.
    pub fn attachments(&self) -> Result<crate::attachments::Attachments, CoreError> {
        self.try_attachments()?.ok_or(CoreError::StorageUnavailable)
    }
    fn try_attachments(&self) -> Result<Option<crate::attachments::Attachments>, CoreError> {
        if let Some(attachments) = self.client_cache.attachments.get() {
            return Ok(Some(attachments.clone()));
        }
        let core = self.machine_id()?;
        let client = self.client_id()?;
        let path = self.paths.data.join("clients").join(&self.account);
        let mut open = OPEN_ATTACHMENTS.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|(_, writer)| writer.alive());
        let attachments = match open
            .iter()
            .filter(|(retained, _)| *retained == path)
            .find_map(|(_, writer)| writer.upgrade(core, client))
        {
            Some(attachments) => attachments,
            None => {
                let Some(attachments) = crate::attachments::Attachments::try_open(
                    self.client_directory()?,
                    core,
                    client,
                )?
                else {
                    return Ok(None);
                };
                open.push((path, attachments.downgrade()));
                attachments
            }
        };
        // Cache only an open writer. A previous process's lock is not a retained read error.
        Ok(Some(
            self.client_cache
                .attachments
                .get_or_init(|| attachments)
                .clone(),
        ))
    }
    /// Opens saved attachments for startup, waiting only for the previous writer's lock.
    /// Cancellation leaves no writer; unreadable data fails without retry or replacement.
    pub fn attachments_cancellable(
        &self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<crate::attachments::Attachments>, CoreError> {
        let mut retry = crate::retry::Backoff::new(crate::retry::WaitingFor::AttachmentsLock);
        loop {
            if cancelled() {
                return Ok(None);
            }
            if let Some(attachments) = self.try_attachments()? {
                return Ok(Some(attachments));
            }
            if !retry.pause(cancelled) {
                return Ok(None);
            }
        }
    }
    /// One journal writer for this stable client and original server identity.
    pub fn operation_journal(&self) -> Result<crate::hierarchy::ClientJournal, CoreError> {
        crate::hierarchy::open_client_journal(
            self.client_directory()?,
            self.machine_id()?,
            self.client_id()?,
        )
    }
    /// The journal writer of this handle's identity under `lock`, which the caller took on the
    /// identity directory's `operations.lock`. A CLI holds that lock from sequence allocation
    /// through acknowledgement. A paired route's client records are waited for until
    /// `deadline` at most; ServiceBusy when another holder keeps the route's lock past it.
    pub fn operation_journal_locked(
        &self,
        lock: crate::storage::Lock,
        deadline: std::time::Instant,
    ) -> Result<crate::hierarchy::ClientJournal, CoreError> {
        let directory = self
            .client_directory_until(Some(deadline))?
            .ok_or(CoreError::ServiceBusy)?;
        // A paired route's identities come from its pairing, so reading them takes the route's
        // lock no second time.
        let (core, client) = match &self.direct {
            Some(direct) => (
                direct.paired.pin.core,
                self.effective_client(&direct.paired.client),
            ),
            None => (self.machine_id()?, self.client_id()?),
        };
        crate::hierarchy::open_locked_client_journal(directory, lock, core, client)
    }
    /// Opens the private arrangement without contacting or starting the server.
    pub fn client_view_store(&self) -> Result<crate::client_view::ClientViewStore, CoreError> {
        crate::client_view::ClientViewStore::open(
            self.client_directory()?,
            self.machine_id()?,
            self.client_id()?,
        )
    }
    /// Opens the saved arrangement, waiting only for its lock. Cancellation leaves no writer.
    /// Unreadable data and unavailable storage fail without retry or replacement.
    pub fn client_view_store_cancellable(
        &self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<crate::client_view::ClientViewStore>, CoreError> {
        crate::client_view::ClientViewStore::open_cancellable(
            self.client_directory()?,
            self.machine_id()?,
            self.client_id()?,
            cancelled,
        )
    }
    /// Opens this desktop's continuous Workspace order without requiring a running server.
    /// Call on the account-local handle; remote routes do not own desktop-wide state.
    pub fn workspace_order_store(
        &self,
    ) -> Result<crate::workspace_order::WorkspaceOrderStore, CoreError> {
        if !self.is_account_local() {
            return Err(CoreError::AuthenticationRefused);
        }
        crate::workspace_order::WorkspaceOrderStore::open(
            self.client_directory()?,
            self.client_id()?,
        )
    }

    /// Opens the desktop order for startup, observing cancellation while storage is busy.
    pub fn workspace_order_store_cancellable(
        &self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<crate::workspace_order::WorkspaceOrderStore>, CoreError> {
        if !self.is_account_local() {
            return Err(CoreError::AuthenticationRefused);
        }
        crate::workspace_order::WorkspaceOrderStore::open_cancellable(
            self.client_directory()?,
            self.client_id()?,
            cancelled,
        )
    }

    /// Fingerprints this bound presentation without storage, network or credential access.
    /// Paths, environment values and credentials never contribute to its retained identity.
    pub fn workspace_owner(&self) -> Result<crate::workspace_order::OwnerId, CoreError> {
        let scope = self
            .client_cache
            .scope
            .get()
            .ok_or(CoreError::AuthenticationRefused)?;
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        digest.update(b"spaceterm-workspace-presentation-owner-1\0");
        digest.update(&(scope.application.len() as u64).to_be_bytes());
        digest.update(scope.application.as_bytes());
        digest.update(&scope.core);
        digest.update(&scope.client);
        match &scope.authority {
            ClientAuthority::Local => digest.update(b"account-local\0"),
            ClientAuthority::Direct {
                pairing,
                public_key,
                certificate,
            } => {
                let direct = self
                    .direct
                    .as_ref()
                    .ok_or(CoreError::AuthenticationRefused)?;
                digest.update(b"paired-direct\0");
                digest.update(public_key);
                digest.update(certificate);
                digest.update(pairing);
                digest.update(&direct.id);
            }
        }
        let mut owner = [0; 32];
        owner.copy_from_slice(digest.finish().as_ref());
        Ok(crate::workspace_order::OwnerId::from_bytes(owner))
    }

    /// Names a Workspace on this admitted server without storage or network access.
    pub fn workspace_reference(
        &self,
        workspace: crate::hierarchy::Id,
    ) -> Result<crate::workspace_order::WorkspaceReference, CoreError> {
        Ok(crate::workspace_order::WorkspaceReference {
            owner: self.workspace_owner()?,
            workspace,
        })
    }

    pub fn for_identity(directory_name: &str) -> Result<Self, CoreError> {
        Self::with_paths(Paths::for_identity(directory_name)?)
    }
    /// A CLI connection in the `clients/cli` namespace, as the base identity of `route` or as
    /// `agent`. It never reads the desktop's client record, Saved Connections or credentials.
    pub fn for_cli(
        identity: &str,
        route: CliRoute,
        agent: Option<crate::protocol::AgentName>,
    ) -> Result<Self, CoreError> {
        Self::for_identity(identity)?.into_cli(route, agent)
    }
    fn into_cli(
        self,
        route: CliRoute,
        agent: Option<crate::protocol::AgentName>,
    ) -> Result<Self, CoreError> {
        let mut handle = self;
        handle.development = None;
        match route {
            CliRoute::Local => {
                let cli = CliIdentity::new(None, agent);
                handle.account = cli.account();
                handle.cli = Some(Arc::new(cli));
                Ok(handle)
            }
            CliRoute::Paired {
                route,
                paired,
                connector,
            } => {
                handle.cli = Some(Arc::new(CliIdentity::new(Some(&route), agent)));
                handle.with_direct(route, paired, connector)
            }
        }
    }
    pub(crate) fn with_paths(paths: Paths) -> Result<Self, CoreError> {
        let development = std::env::var_os("SPACETERM_DEVELOPMENT_CLIENT")
            .map(|name| name.into_string().map_err(|_| CoreError::Unsupported))
            .transpose()?;
        let account = match &development {
            Some(name) => development_account(name)?,
            None => "desktop".to_owned(),
        };
        Ok(Self {
            identity: paths.identity.clone(),
            paths,
            account,
            development,
            computer: std::sync::Arc::new(crate::computer_name::SystemComputerName),
            direct: None,
            cli: None,
            shared: std::sync::Arc::default(),
            client_cache: std::sync::Arc::default(),
        })
    }
    fn agent(&self) -> Option<&crate::protocol::AgentName> {
        self.cli.as_ref().and_then(|cli| cli.agent.as_ref())
    }
    /// Whether this route has owning-machine local file authority.
    pub fn is_account_local(&self) -> bool {
        self.direct.is_none()
    }
    /// An independent named desktop with a retained nonsecret identity.
    pub fn for_development_client(name: &str) -> Result<Self, CoreError> {
        let mut core = Self::for_identity("spaceterm-development")?;
        core.account = development_account(name)?;
        core.development = Some(name.to_owned());
        Ok(core)
    }
    /// Admits a new connection through its route's verified authority, without implicit Start,
    /// and returns its carrier and selected version. A local admission waits for a Restart or
    /// Update to finish; `cancelled` ends that wait early.
    /// With `deadline`, the dial, the wait for a Restart or Update and admission end by it.
    /// Without it, admission has its own [`protocol::CONNECTION_LIMIT`] from the handshake on,
    /// however long the dial or that wait took.
    fn connect_admitted(
        &self,
        cancelled: Option<&dyn Fn() -> bool>,
        deadline: Option<std::time::Instant>,
    ) -> Result<(AdmittedWork, ClientScope), CoreError> {
        if cancelled.is_some_and(|cancelled| cancelled()) {
            return Err(CoreError::ServiceBusy);
        }
        let admission =
            || deadline.unwrap_or_else(|| std::time::Instant::now() + protocol::CONNECTION_LIMIT);
        if let Some(direct) = &self.direct {
            let admitted = direct.machine.admit_work(cancelled, deadline)?;
            return Ok((
                admitted,
                self.scope_for(
                    self.effective_client(&direct.paired.client),
                    direct.paired.pin.core,
                ),
            ));
        }
        let wait = match deadline {
            Some(deadline) => self
                .admission_wait()
                .min(deadline.saturating_duration_since(std::time::Instant::now())),
            None => self.admission_wait(),
        };
        crate::service::check_admission(&self.paths, wait, cancelled)?;
        if host::capacity::full(&self.paths)? {
            return Err(CoreError::Capacity);
        }
        let mut stream = host::connect(&self.paths)?;
        let base = self.base_client_id()?;
        let core = self.machine_id()?;
        let admitted = protocol::admit_client_by(
            &mut stream,
            protocol::Caller {
                client: &base,
                name: &self.client_name(),
                agent: self.agent(),
            },
            &core,
            &self.identity,
            admission(),
        );
        self.shared.record_work(&admitted);
        let negotiated = admitted?;
        let carrier =
            crate::connection::unix::UnixCarrier::new(stream).map_err(|_| CoreError::Protocol)?;
        Ok((
            AdmittedWork {
                carrier: Box::new(carrier),
                selected: negotiated.selected,
            },
            self.scope_for(self.effective_client(&base), core),
        ))
    }
    pub fn capabilities(&self) -> protocol::capability::Capabilities {
        self.shared.capabilities()
    }

    pub fn core_versions(&self) -> Option<protocol::CoreVersions> {
        self.shared.core_versions()
    }

    pub fn update_facts(&self) -> Option<Arc<crate::update::facts::UpdateFacts>> {
        self.shared.update_facts()
    }

    pub fn detailed_update_facts(&self) -> Option<Arc<crate::update::facts::DetailedUpdateFacts>> {
        self.shared.detailed_update_facts()
    }
    /// Opens a new connection of its own, separate from the shared one. `events` receives its
    /// pushed inventory and health. Dropping every handle of the link closes it.
    pub fn connect(&self, events: Arc<dyn LinkSink>) -> Result<CoreLink, CoreError> {
        self.connect_cancellable(events, None, None)
    }
    fn connect_cancellable(
        &self,
        events: Arc<dyn LinkSink>,
        cancelled: Option<&dyn Fn() -> bool>,
        deadline: Option<std::time::Instant>,
    ) -> Result<CoreLink, CoreError> {
        let (admitted, scope) = self.connect_admitted(cancelled, deadline)?;
        self.bind_scope(scope)?;
        admitted.start(events)
    }
    /// The one live connection this handle and its clones share with the server. Connects when
    /// none is live. A link that ended is never reused; its pending requests already failed.
    pub fn link(&self) -> Result<CoreLink, CoreError> {
        self.link_with(None, None)
    }
    /// [`Self::link`] that connects, waits for a Restart or Update and admits by `deadline`, so
    /// a confirmed action's one deadline also bounds the work it settles first. ServiceBusy when
    /// another caller of this handle is still connecting at `deadline`.
    pub fn link_by(&self, deadline: std::time::Instant) -> Result<CoreLink, CoreError> {
        self.link_with(None, Some(deadline))
    }
    pub fn live_link(&self) -> Option<CoreLink> {
        self.shared.live_link()
    }

    pub fn disconnect(&self) {
        self.shared.disconnect();
    }
    /// [`Self::link`] for a worker that may stop while another caller connects or admission
    /// waits for a Restart or Update. `cancelled` ends those waits with ServiceBusy.
    pub fn link_cancellable(&self, cancelled: &dyn Fn() -> bool) -> Result<CoreLink, CoreError> {
        self.link_with(Some(cancelled), None)
    }
    fn link_with(
        &self,
        cancelled: Option<&dyn Fn() -> bool>,
        deadline: Option<std::time::Instant>,
    ) -> Result<CoreLink, CoreError> {
        self.shared.link_with(
            |events| self.connect_cancellable(events, cancelled, deadline),
            cancelled,
            deadline,
        )
    }

    /// Starts Transfers (ADR 0070) with this Machine. On a paired route file bytes travel on
    /// the work link's QUIC data streams. On this account's own route each data stream is a
    /// connection of its own on the Transfer lane, admitted as the work link's client. A work
    /// link that selected a version without Transfers answers
    /// [`spaceterm_client::transfer::TransferError::Unsupported`].
    pub fn transfers(
        &self,
        policy: spaceterm_client::transfer::ResumePolicy,
    ) -> spaceterm_client::transfer::Transfers {
        spaceterm_client::transfer::Transfers::new(Arc::new(self.clone()), policy)
    }

    /// Opens one account-local data connection of a Transfer.
    fn data_connection(
        &self,
    ) -> Result<std::os::unix::net::UnixStream, spaceterm_client::transfer::DataError> {
        use spaceterm_client::transfer::DataError;
        let admitted = (|| {
            let mut stream = host::connect(&self.paths)?;
            let base = self.base_client_id()?;
            let core = self.machine_id()?;
            protocol::admit_lane(
                &mut protocol::LocalPreamble(&mut stream),
                protocol::Caller {
                    client: &base,
                    name: &self.client_name(),
                    agent: self.agent(),
                },
                &core,
                &self.identity,
                (
                    protocol::Lane::Transfer,
                    &protocol::Lane::Transfer.offered(),
                ),
                std::time::Instant::now() + protocol::CONNECTION_LIMIT,
            )
            .map_err(CoreError::from)?;
            // Admission ran with deadlines. The file bytes that follow block.
            stream
                .set_nonblocking(false)
                .map_err(|_| CoreError::Protocol)?;
            Ok(stream)
        })();
        admitted.map_err(|error| match error {
            // SpaceTerm Core serves as many data connections as it allows.
            CoreError::Capacity => DataError::Busy,
            _ => DataError::Lost,
        })
    }

    #[cfg(feature = "test-support")]
    pub fn adopt(&self, link: CoreLink) {
        self.shared.adopt(link);
    }

    pub fn link_generation(&self) -> u64 {
        self.shared.link_generation()
    }

    pub fn subscribe(&self, sink: Weak<dyn LinkSink>) {
        self.shared.subscribe(sink);
    }
    /// Checks an existing server through the shared connection, connecting only when none is
    /// live. Never sets up storage or starts it.
    pub fn refresh(&self) -> Result<AuthenticatedStatus, CoreError> {
        self.refresh_with(None)
    }
    /// [`Self::refresh`] for a caller that may stop while admission waits for a Restart or
    /// Update. `cancelled` ends that wait with ServiceBusy.
    pub fn refresh_cancellable(
        &self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<AuthenticatedStatus, CoreError> {
        let mut retry = crate::retry::Backoff::new(crate::retry::WaitingFor::LocalAdmission);
        loop {
            if cancelled() {
                return Err(CoreError::ServiceBusy);
            }
            match self.refresh_with(Some(cancelled)) {
                Err(CoreError::Capacity) if self.direct.is_none() => {
                    if !retry.pause(cancelled) {
                        return Err(CoreError::ServiceBusy);
                    }
                }
                result => return result,
            }
        }
    }
    fn refresh_with(
        &self,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> Result<AuthenticatedStatus, CoreError> {
        if self.direct.is_none() {
            crate::service::check_admission(&self.paths, self.admission_wait(), cancelled)?;
            self.machine_id()?;
        }
        let work = self
            .link_with(cancelled, None)?
            .work()
            .ok_or(CoreError::Protocol)?;
        Ok(AuthenticatedStatus { work })
    }
    /// Explicit first setup retains a nonsecret server identity. It never changes Stop intent.
    pub fn setup(&self) -> Result<(), CoreError> {
        if self.direct.is_some() {
            return Err(CoreError::Unsupported);
        }
        let data = Directory::open(&self.paths.data, true)?;
        let _setup = data.lock("setup.lock", false)?;
        data.read_or_create()?;
        self.client_id()?;
        Ok(())
    }
}

impl spaceterm_client::transfer::TransferRoute for MachineConnection {
    fn connect(
        &self,
        deadline: std::time::Instant,
    ) -> Result<Arc<dyn spaceterm_client::transfer::TransferLink>, CoreError> {
        use spaceterm_client::transfer::WorkLink;
        let link = self.link_by(deadline)?;
        if self.direct.is_some() {
            return Ok(WorkLink::with_streams(link));
        }
        let handle = self.clone();
        Ok(WorkLink::with_connections(
            link,
            Arc::new(move || handle.data_connection()),
        ))
    }
}

impl MachineConnection {
    /// Retains only caller-supplied nonsecret fences. No storage, network or credential access.
    pub fn direct(
        identity: &str,
        route: [u8; 32],
        paired: crate::direct::PairedDevice,
        connector: std::sync::Arc<dyn crate::direct::DirectConnector>,
    ) -> Result<Self, CoreError> {
        Self::for_identity(identity)?.with_direct(route, paired, connector)
    }
    /// The revision of the Workspace Inventory this paired route retained, read without network,
    /// credential or lock access. `None` when it retained none it can read.
    pub fn retained_inventory_revision(&self) -> Option<u64> {
        let direct = self.direct.as_ref()?;
        let directory =
            Directory::open(&self.paths.data.join("clients").join(&self.account), false).ok()?;
        crate::client_view::retained_revision(
            &directory,
            direct.paired.pin.core,
            self.effective_client(&direct.paired.client),
        )
    }
    fn with_direct(
        self,
        route: [u8; 32],
        paired: crate::direct::PairedDevice,
        connector: std::sync::Arc<dyn crate::direct::DirectConnector>,
    ) -> Result<Self, CoreError> {
        let machine = self.paired_machine(route, paired, connector)?;
        self.retain_paired(machine)
    }

    fn paired_machine(
        &self,
        route: [u8; 32],
        paired: crate::direct::PairedDevice,
        connector: Arc<dyn crate::direct::DirectConnector>,
    ) -> Result<PairedMachine, CoreError> {
        let computer = Arc::clone(&self.computer);
        let development = self.development.clone();
        let cli = self.cli.clone();
        let name = Arc::new(move || {
            let computer = computer.computer_name();
            if let Some(cli) = &cli {
                return crate::pane::control::ClientName::for_cli(
                    computer.as_deref(),
                    cli.agent.as_ref(),
                );
            }
            crate::pane::control::ClientName::for_computer(
                computer.as_deref(),
                development.as_deref(),
            )
        });
        PairedMachine::new(
            &self.identity,
            route,
            paired,
            connector,
            name,
            self.agent().cloned(),
            Arc::new(crate::connection::route_signal::client_signal),
        )
    }

    fn retain_paired(mut self, machine: PairedMachine) -> Result<Self, CoreError> {
        let route = *machine.route();
        let paired = machine.paired().clone();
        if paired.pin.build != self.identity || machine.agent() != self.agent() {
            return Err(CoreError::AuthenticationRefused);
        }
        self.shared = Arc::clone(machine.work());
        self.account = match &self.cli {
            Some(cli) => cli.account(),
            None => direct_account(&self.account, &route),
        };
        self.direct = Some(std::sync::Arc::new(DirectRoute {
            id: route,
            paired,
            machine,
        }));
        self.client_cache = Arc::default();
        let direct = self
            .direct
            .as_ref()
            .ok_or(CoreError::AuthenticationRefused)?;
        self.bind_scope(self.scope_for(
            self.effective_client(&direct.paired.client),
            direct.paired.pin.core,
        ))?;
        Ok(self)
    }
    fn direct_manage(
        &self,
        request: crate::direct::Management,
    ) -> Result<crate::direct::ManagementReply, crate::direct::DirectError> {
        let reply = self
            .link()
            .and_then(|link| {
                link.request(crate::protocol::Operation::Direct(request))
                    .map_err(CoreError::from)
            })
            .map_err(crate::direct::DirectError::from)?
            .wait()
            .map_err(|error| crate::direct::DirectError::from(CoreError::from(error)))?;
        match reply {
            crate::protocol::ReplyBody::Direct(reply) => reply,
            _ => Err(crate::direct::DirectError::InvalidRequest),
        }
    }
    /// This handle's service lane, which answers across protocol majors. Opening it never starts
    /// a server.
    pub fn service_lane(&self) -> Result<crate::service::lane::client::Lane, CoreError> {
        if self.direct.is_some() {
            self.client_directory()?;
        }
        self.lane()
    }
    /// [`Self::service_lane`] that waits for a paired route's client records until `deadline` at
    /// most, so a confirmed action's one deadline also bounds admitting its route.
    pub fn service_lane_by(
        &self,
        deadline: std::time::Instant,
    ) -> Result<crate::service::lane::client::Lane, crate::service::lane::client::LaneError> {
        use crate::service::lane::client::LaneError;
        if self.direct.is_some()
            && self
                .client_directory_until(Some(deadline))
                .map_err(LaneError::Core)?
                .is_none()
        {
            return Err(LaneError::Deadline);
        }
        self.lane().map_err(LaneError::Core)
    }
    /// [`Self::service_operations`] that waits for a paired route's client records until
    /// `deadline` at most.
    pub fn service_operations_by(
        &self,
        deadline: std::time::Instant,
    ) -> Result<
        crate::service::lane::admin::PendingOperations,
        crate::service::lane::client::LaneError,
    > {
        use crate::service::lane::client::LaneError;
        self.client_directory_until(Some(deadline))
            .map_err(LaneError::Core)?
            .map(crate::service::lane::admin::pending_operations)
            .ok_or(LaneError::Deadline)
    }
    /// This handle's service lane, once its route's client records were checked.
    fn lane(&self) -> Result<crate::service::lane::client::Lane, CoreError> {
        if let Some(direct) = &self.direct {
            return Ok(direct.machine.service_lane());
        }
        Ok(crate::service::lane::client::local(
            self.paths.clone(),
            self.machine_id()?,
            self.base_client_id()?,
            self.client_name(),
            self.agent().cloned(),
            self.shared.admitted_lanes(),
        ))
    }
    /// The service operations this handle's Client Identity admitted over its lane and has not
    /// acknowledged, kept with its other client records for this route.
    pub fn service_operations(
        &self,
    ) -> Result<crate::service::lane::admin::PendingOperations, CoreError> {
        Ok(crate::service::lane::admin::pending_operations(
            self.client_directory()?,
        ))
    }
    pub fn direct_status(&self) -> Result<crate::direct::DirectStatus, crate::direct::DirectError> {
        match self.direct_manage(crate::direct::Management::Status)? {
            crate::direct::ManagementReply::Status(status) => Ok(status),
            _ => Err(crate::direct::DirectError::InvalidRequest),
        }
    }
    /// Select a bind policy and whether Network Access is on atomically. None retains the configured address.
    pub fn set_direct_policy(
        &self,
        policy: Option<crate::direct::NetworkPolicy>,
        enabled: bool,
    ) -> Result<crate::direct::DirectStatus, crate::direct::DirectError> {
        match self.direct_manage(crate::direct::Management::SetPolicy { policy, enabled })? {
            crate::direct::ManagementReply::Status(status) => Ok(status),
            _ => Err(crate::direct::DirectError::InvalidRequest),
        }
    }
    /// Opens an invitation that advertises an authority, or the server's own choice.
    pub fn invite_device(
        &self,
        advertise: Option<String>,
    ) -> Result<crate::direct::Invitation, crate::direct::DirectError> {
        match self.direct_manage(crate::direct::Management::Invite { advertise })? {
            crate::direct::ManagementReply::Invitation(text) => {
                crate::direct::Invitation::parse(&text)
            }
            _ => Err(crate::direct::DirectError::InvalidRequest),
        }
    }
    pub fn withdraw_invitation(
        &self,
        id: crate::direct::ClaimId,
    ) -> Result<(), crate::direct::DirectError> {
        match self.direct_manage(crate::direct::Management::Withdraw(id))? {
            crate::direct::ManagementReply::Rejected => Ok(()),
            _ => Err(crate::direct::DirectError::InvalidRequest),
        }
    }
    pub fn pairing_claims(
        &self,
        invitation: Option<crate::direct::ClaimId>,
    ) -> Result<Vec<crate::direct::PairingClaim>, crate::direct::DirectError> {
        match self.direct_manage(crate::direct::Management::Claims { invitation })? {
            crate::direct::ManagementReply::Claims(claims) => Ok(claims),
            _ => Err(crate::direct::DirectError::InvalidRequest),
        }
    }
    pub fn approve_device(
        &self,
        claim: &crate::direct::PairingClaim,
    ) -> Result<crate::direct::DeviceInfo, crate::direct::DirectError> {
        match self.direct_manage(crate::direct::Management::Approve(claim.clone()))? {
            crate::direct::ManagementReply::Approved(device) => Ok(device),
            _ => Err(crate::direct::DirectError::InvalidRequest),
        }
    }
    pub fn reject_device(
        &self,
        claim: crate::direct::ClaimId,
    ) -> Result<(), crate::direct::DirectError> {
        match self.direct_manage(crate::direct::Management::Reject(claim))? {
            crate::direct::ManagementReply::Rejected => Ok(()),
            _ => Err(crate::direct::DirectError::InvalidRequest),
        }
    }
    pub fn paired_devices(
        &self,
    ) -> Result<Vec<crate::direct::DeviceInfo>, crate::direct::DirectError> {
        match self.direct_manage(crate::direct::Management::Devices)? {
            crate::direct::ManagementReply::Devices(devices) => Ok(devices),
            _ => Err(crate::direct::DirectError::InvalidRequest),
        }
    }
    pub fn revoke_device(
        &self,
        operation: crate::direct::OperationId,
        target: crate::direct::PairingId,
    ) -> Result<crate::direct::RevocationReceipt, crate::direct::DirectError> {
        match self.direct_manage(crate::direct::Management::Revoke { operation, target })? {
            crate::direct::ManagementReply::Revoked(receipt) => Ok(receipt),
            _ => Err(crate::direct::DirectError::InvalidRequest),
        }
    }
}

fn development_account(name: &str) -> Result<String, CoreError> {
    if name.is_empty()
        || name.len() > 32
        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    {
        return Err(CoreError::Unsupported);
    }
    Ok(format!("desktop-{name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// A CLI command shares its CLI state root while it runs. Admission refuses it at once
    /// while a service operation holds the service lock, because the Core that operation starts
    /// may need the root alone.
    #[test]
    fn a_cli_handle_refuses_admission_while_a_service_operation_runs() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-cli-busy-{:x}",
            u64::from_be_bytes(protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let paths = Paths {
            identity: "spaceterm-development".into(),
            data: root.join("d"),
            state: root.join("state"),
            runtime: root.join("r"),
        };
        let data = Directory::open(&paths.data, true).unwrap();
        data.read_or_create().unwrap();
        // A stopped service waits at admission for an operation that may start it.
        data.write_json(
            c"service.json",
            &serde_json::json!({
                "installation": "a".repeat(64),
                "stopped": true,
                "automatic_start": true,
                "installed": true,
                "removing": false,
                "run": null,
            }),
        )
        .unwrap();
        let operation = data.lock("service.lock", false).unwrap();
        let handle = MachineConnection::with_paths(paths)
            .unwrap()
            .into_cli(CliRoute::Local, None)
            .unwrap();
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sent.send(handle.link().err());
        });
        let refused = received
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the CLI waited at admission");
        assert_eq!(refused, Some(CoreError::ServiceBusy));
        drop(operation);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A CLI agent keeps its state under `clients/cli`, presents its route's base identity, and
    /// is admitted as the identity the server derives from it.
    #[test]
    fn a_cli_agent_is_admitted_as_its_derived_identity_and_stays_in_the_cli_namespace() {
        use std::os::unix::{fs::PermissionsExt, net::UnixListener};

        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-cli-{:x}",
            u64::from_be_bytes(protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let paths = Paths {
            identity: "spaceterm-development".into(),
            data: root.join("d"),
            state: root.join("state"),
            runtime: root.join("r"),
        };
        let machine_id = Directory::open(&paths.data, true)
            .unwrap()
            .read_or_create()
            .unwrap()
            .core;
        let agent: protocol::AgentName = "agent-1".parse().unwrap();
        let base = MachineConnection::with_paths(paths.clone())
            .unwrap()
            .into_cli(CliRoute::Local, None)
            .unwrap();
        let handle = MachineConnection::with_paths(paths.clone())
            .unwrap()
            .into_cli(CliRoute::Local, Some(agent.clone()))
            .unwrap();
        let base_id = base.client_id().unwrap();
        assert_eq!(handle.client_id().unwrap(), agent.client(&base_id));
        assert!(handle.client_name().as_str().ends_with(" CLI agent-1"));
        Directory::open(&paths.runtime, true).unwrap();
        let listener = UnixListener::bind(paths.socket()).unwrap();
        std::fs::set_permissions(paths.socket(), std::fs::Permissions::from_mode(0o600)).unwrap();
        let identity = paths.identity.clone();
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            protocol::admit_core(
                &mut stream,
                &machine_id,
                &identity,
                &crate::protocol::versions_for_tests(),
            )
            .unwrap()
            .work()
        });
        let link = handle.connect(Arc::new(|_: LinkEvent| {})).unwrap();
        let admitted = peer.join().unwrap();
        assert_eq!(admitted.client, agent.client(&base_id));
        assert_eq!(admitted.agent, Some(agent));
        assert_eq!(handle.admitted_client_id().unwrap(), admitted.client);
        assert_eq!(handle.admitted_machine_id().unwrap(), machine_id);
        link.close();
        let clients = paths.data.join("clients");
        assert!(clients.join("cli/routes/local/base/client.json").is_file());
        assert!(clients.join("cli/routes/local/agents/agent-1").is_dir());
        assert!(
            !clients
                .join("cli/routes/local/agents/agent-1/client.json")
                .exists()
        );
        assert!(
            !clients.join("desktop").exists(),
            "the CLI never touches the desktop's state"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// An ordinary connection waits at admission while a Restart holds the service lock, longer
    /// than the protocol's admission budget. Its handshake then still gets that whole budget,
    /// because the budget starts at the handshake. A connection with an explicit deadline ends
    /// that same wait by its deadline instead.
    #[test]
    fn ordinary_admission_gets_its_whole_budget_after_a_restart_wait() {
        use std::os::unix::{fs::PermissionsExt, net::UnixListener};
        use std::time::{Duration, Instant};

        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-wait-{:x}",
            u64::from_be_bytes(protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let paths = Paths {
            identity: "spaceterm-development".into(),
            data: root.join("d"),
            state: root.join("state"),
            runtime: root.join("r"),
        };
        let core = MachineConnection::with_paths(paths.clone()).unwrap();
        core.setup().unwrap();
        let data = Directory::open(&paths.data, false).unwrap();
        // A stopped service waits at admission for the operation that may start it.
        data.write_json(
            c"service.json",
            &serde_json::json!({
                "installation": "a".repeat(64),
                "stopped": true,
                "automatic_start": true,
                "installed": true,
                "removing": false,
                "run": null,
            }),
        )
        .unwrap();
        let operation = data.lock("service.lock", false).unwrap();

        let deadline = Instant::now() + Duration::from_millis(400);
        assert_eq!(core.link_by(deadline).err(), Some(CoreError::ServiceBusy));
        // A wait that ignored the deadline would hold until the operation ends or for
        // OPERATION_LIMIT, three minutes. A loaded machine can deschedule the waiting thread for
        // hundreds of milliseconds past the deadline (382 ms on a CI runner), so the bound sits
        // far above that and far below the wrong wait.
        let late = Instant::now().saturating_duration_since(deadline);
        assert!(
            late < Duration::from_secs(5),
            "the explicit deadline's wait outlived it by {late:?}"
        );

        Directory::open(&paths.runtime, true).unwrap();
        let listener = UnixListener::bind(paths.socket()).unwrap();
        std::fs::set_permissions(paths.socket(), std::fs::Permissions::from_mode(0o600)).unwrap();
        let pin = core.machine_id().unwrap();
        let identity = paths.identity.clone();
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            protocol::admit_core(
                &mut stream,
                &pin,
                &identity,
                &crate::protocol::versions_for_tests(),
            )
            .unwrap()
            .work()
        });
        let service = paths.data.join("service.json");
        let restart = std::thread::spawn(move || {
            std::thread::sleep(protocol::CONNECTION_LIMIT + Duration::from_millis(300));
            // The Restart started the service and releases the lock.
            std::fs::remove_file(service).unwrap();
            drop(operation);
        });
        let started = Instant::now();
        let link = core.connect(Arc::new(|_: LinkEvent| {}));
        assert!(started.elapsed() > protocol::CONNECTION_LIMIT);
        restart.join().unwrap();
        assert!(link.is_ok(), "{:?}", link.err());
        peer.join().unwrap();
        link.unwrap().close();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn local_status_admits_the_protocol_and_binds_the_scope_without_an_operation() {
        use std::os::unix::{fs::PermissionsExt, net::UnixListener};

        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-cap-{:x}",
            u64::from_be_bytes(protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let paths = Paths {
            identity: "spaceterm-development".into(),
            data: root.join("d"),
            state: root.join("state"),
            runtime: root.join("r"),
        };
        let core = MachineConnection::with_paths(paths.clone()).unwrap();
        core.setup().unwrap();
        Directory::open(&paths.runtime, true).unwrap();
        let listener = UnixListener::bind(paths.socket()).unwrap();
        std::fs::set_permissions(paths.socket(), std::fs::Permissions::from_mode(0o600)).unwrap();
        let pin = core.machine_id().unwrap();
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            protocol::admit_core(
                &mut stream,
                &pin,
                &paths.identity,
                &crate::protocol::versions_for_tests(),
            )
            .unwrap()
            .work();
            stream.set_nonblocking(false).unwrap();
            let mut received = Vec::new();
            std::io::Read::read_to_end(&mut stream, &mut received).unwrap();
            received
        });
        assert_eq!(
            core.workspace_owner().err(),
            Some(CoreError::AuthenticationRefused)
        );
        assert_eq!(
            core.refresh(),
            Ok(AuthenticatedStatus {
                work: protocol::version::WORK,
            })
        );
        assert_eq!(
            core.workspace_owner().unwrap(),
            core.clone().workspace_owner().unwrap()
        );
        drop(core);
        assert!(peer.join().unwrap().is_empty(), "status sends no operation");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A Core whose work version has no Transfers admits the client and answers nothing more:
    /// the client refuses every Transfer itself and opens no data connection.
    #[test]
    fn a_local_core_at_work_3_1_answers_transfers_as_unsupported() {
        use std::os::unix::{fs::PermissionsExt, net::UnixListener};

        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-old-{:x}",
            u64::from_be_bytes(protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let paths = Paths {
            identity: "spaceterm-development".into(),
            data: root.join("d"),
            state: root.join("state"),
            runtime: root.join("r"),
        };
        let core = MachineConnection::with_paths(paths.clone()).unwrap();
        core.setup().unwrap();
        Directory::open(&paths.runtime, true).unwrap();
        let listener = UnixListener::bind(paths.socket()).unwrap();
        std::fs::set_permissions(paths.socket(), std::fs::Permissions::from_mode(0o600)).unwrap();
        let pin = core.machine_id().unwrap();
        let identity = paths.identity.clone();
        let peer = std::thread::spawn(move || {
            let mut versions = crate::protocol::versions_for_tests();
            versions.work = protocol::version::ProtocolVersion { major: 3, minor: 1 };
            let (mut stream, _) = listener.accept().unwrap();
            protocol::admit_core(&mut stream, &pin, &identity, &versions)
                .unwrap()
                .work();
            stream.set_nonblocking(false).unwrap();
            let mut received = Vec::new();
            std::io::Read::read_to_end(&mut stream, &mut received).unwrap();
            // No second connection came for file bytes.
            listener.set_nonblocking(true).unwrap();
            assert!(listener.accept().is_err());
            received
        });
        let scratch = root.join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        crate::transfer::scenarios::transfers_are_unsupported(
            &core.transfers(Default::default()),
            &scratch,
        );
        core.disconnect();
        drop(core);
        assert!(
            peer.join().unwrap().is_empty(),
            "a Transfer request never reached a Core without Transfers"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn clones_share_one_live_link_that_fails_together_and_reconnects_after_it_ends() {
        use crate::connection::link::Health;
        use std::os::unix::{fs::PermissionsExt, net::UnixListener};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-link-{:x}",
            u64::from_be_bytes(protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let paths = Paths {
            identity: "spaceterm-development".into(),
            data: root.join("d"),
            state: root.join("state"),
            runtime: root.join("r"),
        };
        let core = MachineConnection::with_paths(paths.clone()).unwrap();
        core.setup().unwrap();
        Directory::open(&paths.runtime, true).unwrap();
        let listener = UnixListener::bind(paths.socket()).unwrap();
        std::fs::set_permissions(paths.socket(), std::fs::Permissions::from_mode(0o600)).unwrap();
        let pin = core.machine_id().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let (sockets, served) = std::sync::mpsc::channel();
        {
            let accepted = Arc::clone(&accepted);
            let identity = paths.identity.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    accepted.fetch_add(1, Ordering::SeqCst);
                    sockets.send(stream.try_clone().unwrap()).unwrap();
                    let identity = identity.clone();
                    std::thread::spawn(move || {
                        let protocol::Admitted { client, name, .. } = protocol::admit_core(
                            &mut stream,
                            &pin,
                            &identity,
                            &crate::protocol::versions_for_tests(),
                        )
                        .unwrap()
                        .work();
                        let (sync, _) = crate::connection::sync::SyncWorker::spawn().unwrap();
                        let environment = host::Environment::for_tests(
                            crate::direct::tests::service(crate::direct::tests::Refusing),
                            sync,
                            None,
                        );
                        let (waker, wake) = crate::connection::io::Waker::new().unwrap();
                        host::serve_admitted(
                            Box::new(crate::connection::unix::UnixCarrier::new(stream).unwrap()),
                            host::Served {
                                peer: crate::connection::service::Peer {
                                    client,
                                    connection: protocol::random().unwrap(),
                                    pairing: None,
                                },
                                name,
                            },
                            crate::connection::outbox::Outbox::new(
                                wake,
                                crate::protocol::version::WORK,
                            ),
                            waker,
                            &environment,
                        );
                    });
                }
            });
        }
        let answers = |link: &CoreLink| {
            matches!(
                link.request(crate::protocol::Operation::Shutdown)
                    .unwrap()
                    .wait(),
                Err(crate::connection::link::RequestError::Refused(
                    crate::pane::Refusal::Unsupported
                ))
            )
        };
        let first = core.link().unwrap();
        let second = core.clone().link().unwrap();
        assert!(answers(&first) && answers(&second));
        assert_eq!(
            accepted.load(Ordering::SeqCst),
            1,
            "clones share one connection"
        );
        let generation = core.link_generation();
        assert_ne!(generation, 0);
        assert_eq!(core.clone().link_generation(), generation);
        // The server's end of that connection closes: every holder sees the same failure.
        served
            .recv()
            .unwrap()
            .shutdown(std::net::Shutdown::Both)
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while first.health() == Health::Live || second.health() == Health::Live {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(first.health(), second.health());
        let third = core.link().unwrap();
        assert!(answers(&third));
        assert_eq!(
            accepted.load(Ordering::SeqCst),
            2,
            "an ended link reconnects once"
        );
        let reconnected = core.clone().link_generation();
        assert!(
            ![0, generation].contains(&reconnected),
            "a new link has a new identity"
        );
        assert!(answers(&core.clone().link().unwrap()));
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
        core.clone().disconnect();
        assert_eq!(
            third.health(),
            Health::Closed(crate::connection::link::LinkError::Closed)
        );
        // A paired route's Reconnect creates a new handle. Its first link must not share a
        // generation with an earlier handle's first link, or facts read over that link stay.
        let other = MachineConnection::with_paths(paths.clone()).unwrap();
        assert!(!other.same_handle(&core));
        assert!(answers(&other.link().unwrap()));
        assert!(
            ![0, generation, reconnected].contains(&other.link_generation()),
            "a separately created handle's link has a new identity"
        );
        drop((first, second, third, core, other));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn paired_direct_policy_changes_are_refused_without_changing_policy_or_other_connections() {
        use crate::direct::{self, DirectConnection, DirectConnector, Management, ManagementReply};
        struct Connector {
            endpoint: String,
            paired: direct::PairedDevice,
            credential: direct::DeviceCredential,
        }
        impl DirectConnector for Connector {
            fn connect(&self) -> Result<DirectConnection, direct::DirectError> {
                DirectConnection::connect(&self.endpoint, &self.paired, &self.credential)
            }
        }
        for change_address in [false, true] {
            let fixture = direct::tests::Fixture::new();
            fixture.enable();
            let credential = direct::DeviceCredential::generate().unwrap();
            let paired = fixture.enroll(&credential);
            let endpoint = fixture.endpoint();
            // Refusing administration must preserve the same pairing's other transport.
            let other_worker = fixture.serve_next();
            let connection = DirectConnection::connect(&endpoint, &paired, &credential).unwrap();
            let other =
                direct::tests::admitted(connection, &paired.client, "Other view", &paired).unwrap();
            let occupied = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let policy = change_address
                .then(|| direct::NetworkPolicy::new(occupied.local_addr().unwrap()).unwrap());
            let local = MachineConnection::with_paths(fixture.paths.clone())
                .unwrap()
                .with_direct(
                    [42; 32],
                    paired.clone(),
                    Arc::new(Connector {
                        endpoint,
                        paired,
                        credential,
                    }),
                )
                .unwrap();
            let ManagementReply::Status(initial) = fixture.management(Management::Status).unwrap()
            else {
                panic!()
            };
            let issuer_worker = fixture.serve_next();
            let result = local.set_direct_policy(policy.clone(), policy.is_some());
            // The request used the handle's shared connection, which ends with the handle.
            drop(local);
            let _ = issuer_worker.join().unwrap();
            let ManagementReply::Status(observed) = fixture.management(Management::Status).unwrap()
            else {
                panic!()
            };
            assert_eq!(result, Err(direct::DirectError::AuthenticationRefused));
            assert_eq!(observed.enabled, initial.enabled);
            assert_eq!(observed.policy, initial.policy);
            assert!(matches!(direct::tests::manage(&other, Management::Status),
                Ok(ManagementReply::Status(status))
                if status.enabled == initial.enabled && status.policy == initial.policy));
            drop(other);
            let _ = other_worker.join().unwrap();
            assert!(
                matches!(fixture.management(Management::Devices), Ok(ManagementReply::Devices(devices)) if devices.len() == 1)
            );
            fixture.state.lock().unwrap().stop();
            let reopened = direct::host::State::open(&fixture.paths).unwrap();
            let (ManagementReply::Status(restored), _) = reopened
                .lock()
                .unwrap()
                .manage(None, Management::Status)
                .unwrap()
            else {
                panic!()
            };
            assert_eq!(
                restored.policy, initial.policy,
                "refused remote administration must not change retained listener policy"
            );
            assert_eq!(restored.enabled, initial.enabled);
            reopened.lock().unwrap().stop();
        }
    }

    #[test]
    fn queued_connections_cancel_before_the_shared_probe_finishes() {
        use crate::direct::{DirectConnection, DirectConnector, DirectError};
        use std::sync::{
            Barrier,
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc,
        };
        use std::time::Duration;

        struct Probe {
            calls: AtomicUsize,
            entered: mpsc::SyncSender<()>,
            release: Mutex<mpsc::Receiver<()>>,
        }
        impl DirectConnector for Probe {
            fn connect(&self) -> Result<DirectConnection, DirectError> {
                if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    self.entered.send(()).unwrap();
                    self.release
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10))
                        .unwrap();
                }
                Err(DirectError::Transport)
            }
        }
        struct Release(mpsc::SyncSender<()>);
        impl Drop for Release {
            fn drop(&mut self) {
                let _ = self.0.try_send(());
            }
        }
        let (entered, probing) = mpsc::sync_channel(1);
        let (release, held) = mpsc::sync_channel(1);
        let release = Release(release);
        let probe = Arc::new(Probe {
            calls: AtomicUsize::new(0),
            entered,
            release: Mutex::new(held),
        });
        let core = MachineConnection::direct(
            "spaceterm-development",
            [3; 32],
            paired_identity(),
            probe.clone(),
        )
        .unwrap();
        let owner = std::thread::spawn({
            let core = core.clone();
            move || core.link().err()
        });
        probing.recv_timeout(Duration::from_secs(5)).unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let queued = Arc::new(Barrier::new(3));
        let (finished, finished_calls) = mpsc::channel();
        let callers: Vec<_> = (0..2)
            .map(|_| {
                let (core, closed, queued, finished) = (
                    core.clone(),
                    Arc::clone(&closed),
                    Arc::clone(&queued),
                    finished.clone(),
                );
                std::thread::spawn(move || {
                    queued.wait();
                    let result = core.link_cancellable(&|| closed.load(Ordering::Acquire));
                    finished.send(result.err()).unwrap();
                })
            })
            .collect();
        queued.wait();
        closed.store(true, Ordering::Release);
        let outcomes: Vec<_> = (0..2)
            .map(|_| finished_calls.recv_timeout(Duration::from_secs(2)))
            .collect();
        // Always release and join the probe, including on the pre-fix failure path.
        drop(release);
        assert_eq!(
            owner.join().unwrap(),
            Some(CoreError::Direct(DirectError::Transport))
        );
        for caller in callers {
            caller.join().unwrap();
        }
        assert!(
            outcomes
                .iter()
                .all(|result| *result == Ok(Some(CoreError::ServiceBusy))),
            "cancelled callers waited behind the probe: {outcomes:?}"
        );
        assert_eq!(
            probe.calls.load(Ordering::SeqCst),
            1,
            "cancelled callers dialed again"
        );
    }

    struct NoConnect;
    impl crate::direct::DirectConnector for NoConnect {
        fn connect(&self) -> Result<crate::direct::DirectConnection, crate::direct::DirectError> {
            panic!("retained state must not contact QUIC")
        }
    }
    fn paired_identity() -> crate::direct::PairedDevice {
        crate::direct::PairedDevice {
            pin: crate::direct::MachinePin {
                build: "spaceterm-development".into(),
                core: [7; 32],
                public_key: [8; 32],
                certificate: [9; 32],
            },
            pairing: [10; 32],
            client: [11; 32],
        }
    }
    fn direct_fixture(
        root: &std::path::Path,
        paired: crate::direct::PairedDevice,
    ) -> MachineConnection {
        let mut local = MachineConnection::for_development_client("first").unwrap();
        local.identity = paired.pin.build.clone();
        local.paths = Paths {
            identity: paired.pin.build.clone(),
            data: root.join("data"),
            state: root.join("state"),
            runtime: root.join("runtime"),
        };
        local
            .with_direct([3; 32], paired, Arc::new(NoConnect))
            .unwrap()
    }
    #[test]
    fn desktop_route_context_recovers_after_account_lookup_fails_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let attempts = Arc::new(AtomicUsize::new(0));
        let lookup = Arc::clone(&attempts);
        let data = std::path::PathBuf::from("/test-account-data");
        let path = data.clone();
        let accounts = PairedClients::new(move || {
            if lookup.fetch_add(1, Ordering::AcqRel) == 0 {
                return Err(CoreError::StorageUnavailable);
            }
            MachineConnection::with_paths(Paths {
                identity: "spaceterm-development".into(),
                data: path.clone(),
                state: "/test-account-state".into(),
                runtime: "/test-runtime".into(),
            })
        });
        assert_eq!(accounts.prepare(), Err(CoreError::StorageUnavailable));
        assert!(matches!(
            accounts.offline([3; 32], paired_identity()),
            Err(CoreError::StorageUnavailable)
        ));
        accounts.prepare().unwrap();
        let mut paired = paired_identity();
        let first = accounts.offline([3; 32], paired.clone()).unwrap();
        paired.pairing = [19; 32];
        paired.client = [20; 32];
        let replacement = accounts.offline([3; 32], paired).unwrap();
        accounts.prepare().unwrap();
        assert_eq!(attempts.load(Ordering::Acquire), 2);
        assert_eq!(first.client_scope().unwrap().directory, data);
        assert_eq!(first.admitted_client_id().unwrap(), [11; 32]);
        assert_eq!(replacement.admitted_client_id().unwrap(), [20; 32]);
    }

    #[test]
    fn desktop_route_context_does_not_hold_an_attachment_writer_open() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-route-context-{:x}",
            u128::from_be_bytes(protocol::random().unwrap()[..16].try_into().unwrap())
        ));
        let fixture_root = root.clone();
        let accounts = PairedClients::new(move || {
            MachineConnection::with_paths(Paths {
                identity: "spaceterm-development".into(),
                data: fixture_root.join("data"),
                state: fixture_root.join("state"),
                runtime: fixture_root.join("runtime"),
            })
        });
        accounts.prepare().unwrap();
        let first = accounts.offline([3; 32], paired_identity()).unwrap();
        let second = accounts.offline([3; 32], paired_identity()).unwrap();
        let directory = first.client_directory().unwrap();
        first.attachments().unwrap();
        second.attachments().unwrap();
        assert!(directory.try_lock("attachments.lock").unwrap().is_none());
        drop(first);
        drop(second);
        assert!(directory.try_lock("attachments.lock").unwrap().is_some());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Another command holds the paired route's lock while a confirmed action opens its lane.
    /// Admitting the route waits no later than the action's one deadline, and once the lock is
    /// free the same handle opens its lane and its record.
    #[test]
    fn a_held_route_lock_ends_a_confirmed_lane_opening_at_its_deadline() {
        use crate::service::lane::client::LaneError;
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-route-lock-{:x}",
            u64::from_be_bytes(protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let remote = direct_fixture(&root, paired_identity());
        let records = Directory::open(
            &remote.paths.data.join("clients").join(&remote.account),
            true,
        )
        .unwrap();
        let held = records.lock(ROUTE_LOCK, false).unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
        assert_eq!(
            remote.service_lane_by(deadline).err(),
            Some(LaneError::Deadline)
        );
        assert!(
            std::time::Instant::now() < deadline + std::time::Duration::from_millis(200),
            "the lane opening ended at its deadline"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
        assert!(matches!(
            remote.service_operations_by(deadline),
            Err(LaneError::Deadline)
        ));

        drop(held);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
        assert!(remote.service_lane_by(deadline).is_ok());
        assert!(remote.service_operations_by(deadline).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A confirmed action on a paired CLI route settles the identity's pending Workspace edit
    /// after its service lane opened. The work connection authenticates and then stalls, and
    /// another command holds the route's lock while the journal opens. Both end by the action's
    /// one deadline, well before the work connection's own admission budget, and the pending
    /// edit stays for a later command.
    #[test]
    fn a_stalled_work_admission_and_a_held_route_lock_end_journal_recovery_at_its_deadline() {
        use crate::direct::{self, DirectConnection, DirectConnector, DirectError};
        use std::time::{Duration, Instant};
        struct Connector {
            endpoint: String,
            paired: direct::PairedDevice,
            credential: direct::DeviceCredential,
        }
        impl DirectConnector for Connector {
            fn connect(&self) -> Result<DirectConnection, DirectError> {
                self.connect_by(Instant::now() + Duration::from_secs(30))
            }
            fn connect_by(&self, deadline: Instant) -> Result<DirectConnection, DirectError> {
                DirectConnection::connect_until(
                    &self.endpoint,
                    &self.paired,
                    &self.credential,
                    deadline,
                )
            }
        }
        let fixture = direct::tests::Fixture::new();
        fixture.enable();
        let credential = direct::DeviceCredential::generate().unwrap();
        let paired = fixture.enroll(&credential);
        let remote = MachineConnection::with_paths(fixture.paths.clone())
            .unwrap()
            .into_cli(
                CliRoute::Paired {
                    route: [42; 32],
                    paired: paired.clone(),
                    connector: Arc::new(Connector {
                        endpoint: fixture.endpoint(),
                        paired,
                        credential,
                    }),
                },
                None,
            )
            .unwrap();
        let records = Directory::open(
            &remote.paths.data.join("clients").join(&remote.account),
            true,
        )
        .unwrap();
        let mutation = crate::hierarchy::Mutation::CreateWorkspace {
            name: "Pending".into(),
            directory: None,
            group: None,
            control: crate::hierarchy::CreateControl::Unclaimed,
        };
        let far = Instant::now() + Duration::from_secs(5);
        remote
            .operation_journal_locked(records.lock("operations.lock", false).unwrap(), far)
            .unwrap()
            .submit(4, mutation.clone())
            .unwrap();
        assert!(remote.service_lane_by(far).is_ok());

        let (release, stalled) = std::sync::mpsc::channel();
        let server = direct::tests::authenticate_then_stall(&fixture.state, stalled);
        let deadline = Instant::now() + Duration::from_millis(600);
        assert!(remote.link_by(deadline).is_err());
        let late = Instant::now().saturating_duration_since(deadline);
        drop(release);
        server.join().unwrap();
        assert!(
            late < Duration::from_millis(300),
            "the stalled work admission outlived the deadline by {late:?}"
        );

        let held = records.lock(ROUTE_LOCK, false).unwrap();
        let deadline = Instant::now() + Duration::from_millis(300);
        assert_eq!(
            remote
                .operation_journal_locked(records.lock("operations.lock", false).unwrap(), deadline)
                .err(),
            Some(CoreError::ServiceBusy)
        );
        assert!(
            Instant::now() < deadline + Duration::from_millis(200),
            "the journal opening outlived the deadline"
        );
        drop(held);
        let journal = remote
            .operation_journal_locked(records.lock("operations.lock", false).unwrap(), far)
            .unwrap();
        let pending = journal.pending().unwrap();
        assert_eq!((pending.sequence, &pending.mutation), (4, &mutation));
    }

    #[test]
    fn workspace_owners_distinguish_full_pins_clients_pairings_and_saved_routes() {
        let paired = paired_identity();
        let reference = direct_fixture(std::path::Path::new("/unused"), paired.clone())
            .workspace_reference([42; 32])
            .unwrap();
        for (field, changed) in [
            ("application identity", {
                let mut changed = paired.clone();
                changed.pin.build = "spaceterm-preflight".into();
                changed
            }),
            ("server", {
                let mut changed = paired.clone();
                changed.pin.core[0] ^= 1;
                changed
            }),
            ("public key", {
                let mut changed = paired.clone();
                changed.pin.public_key[0] ^= 1;
                changed
            }),
            ("certificate", {
                let mut changed = paired.clone();
                changed.pin.certificate[0] ^= 1;
                changed
            }),
            ("client", {
                let mut changed = paired.clone();
                changed.client[0] ^= 1;
                changed
            }),
            ("pairing", {
                let mut changed = paired.clone();
                changed.pairing[0] ^= 1;
                changed
            }),
        ] {
            let other = direct_fixture(std::path::Path::new("/unused"), changed);
            assert_ne!(
                other.workspace_reference(reference.workspace).unwrap(),
                reference,
                "changing {field} must not reuse another presentation's order"
            );
        }
        let other_route = MachineConnection::direct(
            "spaceterm-development",
            [4; 32],
            paired,
            Arc::new(NoConnect),
        )
        .unwrap();
        assert_ne!(
            other_route
                .workspace_reference(reference.workspace)
                .unwrap(),
            reference,
            "two saved routes retain independent presentations even with identical pairing fences"
        );
    }

    #[test]
    fn local_and_direct_workspace_owners_stay_distinct_when_machine_and_client_ids_collide() {
        let paired = paired_identity();
        let local = MachineConnection::for_development_client("first").unwrap();
        // Supply the admitted identity at the transport boundary without starting a server.
        local
            .bind_scope(local.scope_for(paired.client, paired.pin.core))
            .unwrap();
        let remote = direct_fixture(std::path::Path::new("/unused"), paired);
        assert_ne!(
            local.workspace_reference([42; 32]).unwrap(),
            remote.workspace_reference([42; 32]).unwrap()
        );
    }

    #[test]
    fn workspace_owners_ignore_storage_paths_and_development_client_environment_names() {
        let paired = paired_identity();
        let original = direct_fixture(std::path::Path::new("/first"), paired.clone());
        let mut relaunched = MachineConnection::for_development_client("second").unwrap();
        relaunched.paths.data = std::path::PathBuf::from("/second");
        let relaunched = relaunched
            .with_direct([3; 32], paired, Arc::new(NoConnect))
            .unwrap();
        assert_eq!(
            [
                original.clone().workspace_owner().unwrap(),
                relaunched.workspace_owner().unwrap()
            ],
            [original.workspace_owner().unwrap(); 2]
        );
    }

    #[test]
    fn desktop_workspace_order_is_available_offline_and_isolated_from_other_clients_and_routes() {
        use crate::workspace_order::{OwnerId, WorkspaceOrder, WorkspaceReference};
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-desktop-order-{:x}",
            u128::from_be_bytes(protocol::random().unwrap()[..16].try_into().unwrap())
        ));
        let local = |name| {
            let mut connection = MachineConnection::for_development_client(name).unwrap();
            connection.paths = Paths {
                identity: "spaceterm-development".into(),
                data: root.join("data"),
                state: root.join("state"),
                runtime: root.join("runtime"),
            };
            connection
        };
        let a = WorkspaceReference {
            owner: OwnerId::from_bytes([1; 32]),
            workspace: [3; 32],
        };
        let b = WorkspaceReference {
            owner: OwnerId::from_bytes([2; 32]),
            workspace: [3; 32],
        };
        let mut order = WorkspaceOrder::default();
        order.record(&[b, a]).unwrap();
        {
            let connection = local("first");
            assert_eq!(
                connection.client_scope().err(),
                Some(CoreError::AuthenticationRefused)
            );
            connection
                .workspace_order_store()
                .unwrap()
                .save(order)
                .unwrap();
        }
        assert_eq!(
            local("first")
                .workspace_order_store()
                .unwrap()
                .order()
                .restore(&[a, b]),
            [b, a]
        );
        assert_eq!(
            local("second").workspace_order_store().unwrap().order(),
            &WorkspaceOrder::default()
        );
        let remote = direct_fixture(&root, paired_identity());
        assert_eq!(
            remote.workspace_reference([3; 32]).unwrap().owner,
            remote.workspace_owner().unwrap()
        );
        assert_eq!(
            remote.workspace_order_store().err(),
            Some(CoreError::AuthenticationRefused)
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn paired_relaunch_keeps_originals_attachments_and_views_and_refuses_rebinding() {
        use crate::{
            client_view::{ClientView, Layout, LayoutNode, TabView, WorkspaceView},
            hierarchy::Mutation,
        };
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-original-{:x}",
            u64::from_be_bytes(protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let first = direct_fixture(&root, paired_identity());
        let reference = first.workspace_reference([9; 32]).unwrap();
        let client = first.client_id().unwrap();
        let mutation = Mutation::CreateWorkspace {
            name: "Remote original".into(),
            directory: None,
            group: None,
            control: crate::hierarchy::CreateControl::Creator,
        };
        first
            .operation_journal()
            .unwrap()
            .submit(3, mutation.clone())
            .unwrap();
        let view = ClientView {
            workspaces: vec![WorkspaceView {
                workspace: [9; 32],
                tabs: vec![TabView {
                    tab: [10; 32],
                    layout: Layout {
                        nodes: vec![LayoutNode::Pane([11; 32])],
                    },
                }],
            }],
        };
        first
            .client_view_store()
            .unwrap()
            .save(view.clone())
            .unwrap();
        let inventory = crate::hierarchy::Inventory {
            revision: 0,
            workspaces: Vec::new(),
            close: None,
            repositories: None,
        };
        first
            .attachments()
            .unwrap()
            .initialize(&inventory, None)
            .unwrap();
        drop(first);
        let relaunched = direct_fixture(&root, paired_identity());
        assert_eq!(relaunched.workspace_reference([9; 32]).unwrap(), reference);
        assert_eq!(relaunched.client_id().unwrap(), client);
        assert_eq!(
            relaunched
                .operation_journal()
                .unwrap()
                .pending()
                .unwrap()
                .mutation,
            mutation
        );
        assert_eq!(relaunched.client_view_store().unwrap().view(), &view);
        assert!(
            !relaunched
                .attachments()
                .unwrap()
                .initialize(&inventory, None)
                .unwrap()
        );
        drop(relaunched);
        let mut changed = paired_identity();
        changed.client[0] ^= 1;
        let redirected = direct_fixture(&root, changed);
        assert!(matches!(
            redirected.operation_journal(),
            Err(CoreError::AuthenticationRefused)
        ));
        drop(redirected);
        let restored = direct_fixture(&root, paired_identity());
        assert_eq!(
            restored
                .operation_journal()
                .unwrap()
                .pending()
                .unwrap()
                .mutation,
            mutation
        );
        drop(restored);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn handles_to_one_route_share_its_attachment_writer() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-shared-writer-{:x}",
            u64::from_be_bytes(protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let inventory = crate::hierarchy::Inventory {
            revision: 0,
            workspaces: Vec::new(),
            close: None,
            repositories: None,
        };
        // A storage handle reads the route's views while a connection's handle reaches the
        // server, and both write one set of attachments.
        let storage = direct_fixture(&root, paired_identity());
        let connection = direct_fixture(&root, paired_identity());
        assert!(
            storage
                .attachments()
                .unwrap()
                .initialize(&inventory, None)
                .unwrap()
        );
        assert!(
            !connection
                .attachments()
                .unwrap()
                .initialize(&inventory, None)
                .unwrap(),
            "the second handle reads the first handle's choices"
        );
        drop((storage, connection));
        let relaunched = direct_fixture(&root, paired_identity());
        assert!(
            !relaunched
                .attachments()
                .unwrap()
                .initialize(&inventory, None)
                .unwrap(),
            "the writer closes with its last handle and the next one reopens it"
        );
        drop(relaunched);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn attachments_recover_after_initial_setup_on_the_same_client() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-first-setup-{}",
            u128::from_be_bytes(protocol::random().unwrap()[..16].try_into().unwrap())
        ));
        let core = MachineConnection {
            paths: Paths {
                identity: "spaceterm-development".into(),
                data: root.join("data"),
                state: root.join("state"),
                runtime: root.join("runtime"),
            },
            identity: "spaceterm-development".into(),
            account: "desktop".into(),
            development: None,
            computer: std::sync::Arc::new(crate::computer_name::SystemComputerName),
            direct: None,
            cli: None,
            shared: std::sync::Arc::default(),
            client_cache: std::sync::Arc::default(),
        };
        let subscription = core.clone();
        assert!(matches!(
            subscription.attachments(),
            Err(CoreError::NotSetUp)
        ));
        core.setup().unwrap();
        let opened = core.attachments();
        assert!(
            opened.is_ok(),
            "initial setup must recover without relaunch"
        );
        drop(opened);
        drop(subscription);
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn setup_only_recreates_state_after_reset_while_retaining_durable_stop() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-stopped-{}",
            u128::from_be_bytes(protocol::random().unwrap()[..16].try_into().unwrap())
        ));
        let core = MachineConnection {
            paths: Paths {
                identity: "spaceterm-development".into(),
                data: root.join("data"),
                state: root.join("state"),
                runtime: root.join("runtime"),
            },
            identity: "spaceterm-development".into(),
            account: "desktop".into(),
            development: None,
            computer: std::sync::Arc::new(crate::computer_name::SystemComputerName),
            direct: None,
            cli: None,
            shared: std::sync::Arc::default(),
            client_cache: std::sync::Arc::default(),
        };
        let data = Directory::open(&core.paths.data, true).unwrap();
        let stopped = serde_json::json!({
            "installation": "a".repeat(64),
            "stopped": true,
            "automatic_start": true,
            "installed": true,
            "removing": false,
            "run": null,
        });
        data.write_json(c"service.json", &stopped).unwrap();
        assert_eq!(core.refresh(), Err(CoreError::Stopped));
        core.setup().unwrap();
        assert_ne!(data.read().unwrap().core, [0; 32]);
        assert_eq!(
            data.read_json::<serde_json::Value>("service.json").unwrap(),
            Some(stopped)
        );
        assert_eq!(core.refresh(), Err(CoreError::Stopped));
        assert!(!core.paths.runtime.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn relaunch_keeps_each_nonsecret_identity_and_pending_original_bound_to_its_machine() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-client-{}",
            u128::from_be_bytes(protocol::random().unwrap()[..16].try_into().unwrap())
        ));
        let make = |name: &str| MachineConnection {
            paths: Paths {
                identity: "spaceterm-development".into(),
                data: root.join("data"),
                state: root.join("state"),
                runtime: root.join("runtime"),
            },
            identity: "spaceterm-development".into(),
            account: name.into(),
            development: None,
            computer: std::sync::Arc::new(crate::computer_name::SystemComputerName),
            direct: None,
            cli: None,
            shared: std::sync::Arc::default(),
            client_cache: std::sync::Arc::default(),
        };
        let first = make("first");
        let second = make("second");
        assert!(!root.exists(), "construction cannot provision state");
        first.setup().unwrap();
        second.setup().unwrap();
        let id = first.client_id().unwrap();
        assert_ne!(id, second.client_id().unwrap());
        let mutation = crate::hierarchy::Mutation::CreateWorkspace {
            name: "Original".into(),
            directory: None,
            group: None,
            control: crate::hierarchy::CreateControl::Creator,
        };
        {
            let mut journal = first.operation_journal().unwrap();
            journal.submit(3, mutation.clone()).unwrap();
        }
        drop(first);
        let relaunched = make("first");
        assert_eq!(relaunched.client_id().unwrap(), id);
        let journal = relaunched.operation_journal().unwrap();
        assert_eq!(journal.pending().unwrap().mutation, mutation);
        assert!(second.operation_journal().unwrap().pending().is_none());
        drop(journal);
        let directory = Directory::open(&root.join("data"), false).unwrap();
        let mut record = directory.read().unwrap();
        record.core = protocol::random().unwrap();
        directory.write(&record).unwrap();
        assert!(matches!(
            relaunched.operation_journal(),
            Err(CoreError::AuthenticationRefused)
        ));
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod startup_view_tests;
