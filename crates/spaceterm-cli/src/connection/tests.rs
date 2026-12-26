use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use connections::{Interaction, StoreKind, UnpairState};
use spaceterm_core::direct::{
    ComparisonCode, DeviceCredential, Enrollment, MachinePin, PairedDevice, PairingClaim,
    RevocationReceipt,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

fn transaction(store: &ConnectionStore) -> connections::ConnectionTransaction<'_> {
    store.transaction(Instant::now() + Duration::from_secs(30), &|| false)
}

struct Fixture {
    root: PathBuf,
    store: ConnectionStore,
    credentials: Arc<Credentials>,
    network: Network,
    io: Io,
}
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!(
                "spaceterm-client-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        std::fs::create_dir(&root).unwrap();
        let store = spaceterm_core::native_client::connection_store(root.join("core/clients/cli"));
        let interrupted = Arc::new(AtomicBool::new(false));
        Self {
            root,
            store,
            credentials: Arc::new(Credentials::default()),
            network: Network {
                interrupted: interrupted.clone(),
                ..Default::default()
            },
            io: Io {
                interrupted,
                ..Default::default()
            },
        }
    }
    fn provider(&self) -> Provider {
        Provider {
            store: self.credentials.clone(),
            calls: AtomicUsize::new(0),
            unavailable: false,
        }
    }
    fn run(&mut self, command: &MachineCommand) -> CommandOutput {
        self.run_with(command, global())
    }
    fn run_with(&mut self, command: &MachineCommand, global: Global) -> CommandOutput {
        let provider = Provider {
            store: self.credentials.clone(),
            calls: AtomicUsize::new(0),
            unavailable: false,
        };
        Connections {
            identity: "spaceterm-development",
            global: &global,
            store: &self.store,
            credentials: &provider,
            held: &NoHeld,
            network: &self.network,
            io: &mut self.io,
        }
        .run(command)
    }
    fn insert(&self, id: u8, name: &str) -> SavedConnection {
        let key = [id; 32];
        let credential = DeviceCredential::generate().unwrap();
        self.credentials
            .insert(&key, credential.expose_bytes())
            .unwrap();
        let connection = SavedConnection {
            name: name.into(),
            route: [id; 32],
            endpoint: "quic://192.0.2.8:9231".into(),
            paired: paired(),
            credential: key,
            credential_store: StoreKind::Keychain,
            unpair: UnpairState::Paired,
        };
        transaction(&self.store)
            .commit_guarded(|rows| {
                rows.push(connection.clone());
                Ok(())
            })
            .unwrap();
        connection
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}
fn global() -> Global {
    Global {
        machine: None,
        agent: None,
        json: true,
        quiet: false,
        verbose: false,
        no_input: true,
        timeout: None,
    }
}
fn pin() -> MachinePin {
    MachinePin {
        build: "spaceterm-development".into(),
        core: [3; 32],
        public_key: [4; 32],
        certificate: [5; 32],
    }
}
fn paired() -> PairedDevice {
    PairedDevice {
        pin: pin(),
        pairing: [6; 32],
        client: [7; 32],
    }
}
fn invitation() -> String {
    let document = serde_json::json!({ "schema":1, "id":([2;32]), "endpoint":"quic://192.0.2.8:9231", "pin":pin(), "machine_name":"Penguin Fixture", "token":([9;32]), "expires":2000000000u64, "valid_for_seconds":300 });
    format!(
        "spaceterm://pair/{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&document).unwrap())
    )
}
fn add(name: &str) -> MachineCommand {
    MachineCommand::Add {
        name: Some(name.into()),
        trust: true,
        address: None,
    }
}
#[derive(Default)]
struct Credentials {
    values: Mutex<BTreeMap<[u8; 32], Zeroizing<Vec<u8>>>>,
    locked: AtomicBool,
    reads: Mutex<Vec<Interaction>>,
    attempted: Mutex<Zeroizing<Vec<u8>>>,
}
impl CredentialStore for Credentials {
    fn read(
        &self,
        key: &[u8; 32],
        interaction: Interaction,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, CredentialError> {
        self.reads.lock().unwrap().push(interaction);
        if self.locked.load(Ordering::Relaxed) {
            return Err(CredentialError::InteractionRequired);
        }
        Ok(self.values.lock().unwrap().get(key).cloned())
    }
    fn insert(&self, key: &[u8; 32], secret: &[u8]) -> Result<(), CredentialError> {
        *self.attempted.lock().unwrap() = Zeroizing::new(secret.to_vec());
        if self.locked.load(Ordering::Relaxed) {
            return Err(CredentialError::InteractionRequired);
        }
        let mut values = self.values.lock().unwrap();
        if values.contains_key(key) {
            return Err(CredentialError::Unavailable);
        }
        values.insert(*key, Zeroizing::new(secret.to_vec()));
        Ok(())
    }
    fn remove(&self, key: &[u8; 32], interaction: Interaction) -> Result<(), CredentialError> {
        self.reads.lock().unwrap().push(interaction);
        if self.locked.load(Ordering::Relaxed) {
            return Err(CredentialError::InteractionRequired);
        }
        self.values.lock().unwrap().remove(key);
        Ok(())
    }
}
struct Provider {
    store: Arc<Credentials>,
    calls: AtomicUsize,
    unavailable: bool,
}
impl CredentialProvider for Provider {
    fn select(&self) -> Result<SelectedCredentials, CredentialError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if self.unavailable {
            Err(CredentialError::Unavailable)
        } else {
            Ok((StoreKind::Keychain, self.store.clone()))
        }
    }
    fn open(&self, kind: StoreKind) -> Result<Arc<dyn CredentialStore>, CredentialError> {
        let (selected, store) = self.select()?;
        if selected != kind {
            return Err(CredentialError::Unavailable);
        }
        Ok(store)
    }
}

struct NoHeld;
impl HeldOutcomes for NoHeld {
    fn count(&self, _: &[u8; 32]) -> Result<u32, Failure> {
        Ok(0)
    }
}
#[derive(Default)]
struct Network {
    submits: Mutex<Vec<[u8; 32]>>,
    cancels: Mutex<Vec<[u8; 32]>>,
    revocations: Mutex<Vec<[u8; 32]>>,
    barrier: Option<(PathBuf, String)>,
    fail_submit_once: AtomicBool,
    fail_cancel: AtomicBool,
    fail_revocation: AtomicBool,
    interrupt_finish: AtomicBool,
    interrupt_success: AtomicBool,
    interrupted: Arc<AtomicBool>,
}
impl PairingNetwork for Network {
    fn submit(&self, enrollment: &mut Enrollment) -> Result<ComparisonCode, DirectError> {
        self.submits.lock().unwrap().push(enrollment.claim_id());
        if let Some((root, name)) = &self.barrier {
            std::fs::write(root.join(format!("started-{name}")), b"").unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while std::fs::read_dir(root)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().starts_with("started-"))
                .count()
                < 2
            {
                assert!(
                    Instant::now() < deadline,
                    "both joins must reach the network without holding connections.lock"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        if self.fail_submit_once.swap(false, Ordering::Relaxed) {
            return Err(DirectError::Transport);
        }
        Ok(PairingClaim {
            id: enrollment.claim_id(),
            invitation_id: [2; 32],
            core: pin().core,
            device_public_key: [8; 32],
            device_name: "Fixture CLI".into(),
            expires_at_unix_seconds: 2000000000,
            exchange_hash: [0; 32],
        }
        .comparison_code())
    }
    fn finish(&self, _: &mut Enrollment) -> Result<Option<PairedDevice>, DirectError> {
        if self.interrupt_finish.load(Ordering::Relaxed) {
            self.interrupted.store(true, Ordering::Relaxed);
            return Ok(None);
        }
        if self.interrupt_success.load(Ordering::Relaxed) {
            self.interrupted.store(true, Ordering::Relaxed);
        }
        Ok(Some(paired()))
    }
    fn cancel(
        &self,
        enrollment: &mut Enrollment,
    ) -> Result<Option<RevocationReceipt>, DirectError> {
        self.cancels.lock().unwrap().push(enrollment.claim_id());
        if self.fail_cancel.load(Ordering::Relaxed) {
            Err(DirectError::Transport)
        } else {
            Ok(None)
        }
    }
    fn revoke(
        &self,
        connection: &SavedConnection,
        _: &DeviceCredential,
        _: Instant,
    ) -> Result<RevocationReceipt, DirectError> {
        self.revocations.lock().unwrap().push(connection.route);
        if self.fail_revocation.load(Ordering::Relaxed) {
            return Err(DirectError::Transport);
        }
        Ok(RevocationReceipt {
            core: connection.paired.pin.core,
            operation: connection.route,
            target: connection.paired.pairing,
        })
    }
}
#[derive(Default)]
struct Io {
    interrupted: Arc<AtomicBool>,
    events: Vec<ComparisonEvent>,
    reads: usize,
    broken: bool,
    /// Nobody reads the Comparison Code.
    unread: Option<Unread>,
}
/// What ends the wait for a Comparison Code nobody reads.
#[derive(Clone, Copy)]
enum Unread {
    Deadline,
    Interrupt,
}
impl InteractionIo for Io {
    fn interactive(&self) -> bool {
        false
    }
    fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::Relaxed)
    }
    fn invitation(&mut self, _: Instant) -> Result<Zeroizing<String>, Failure> {
        self.reads += 1;
        Ok(Zeroizing::new(invitation()))
    }
    fn consent(&mut self, _: &Invitation, _: Instant) -> Result<bool, Failure> {
        panic!("noninteractive command cannot prompt")
    }
    fn confirm_removal(&mut self, _: &str, _: Instant) -> Result<bool, Failure> {
        panic!("noninteractive command cannot prompt")
    }
    fn comparison(
        &mut self,
        event: &ComparisonEvent,
        _: bool,
        deadline: Instant,
    ) -> Result<(), OutputError> {
        self.events.push(event.clone());
        if let Some(unread) = self.unread {
            match unread {
                Unread::Deadline => {
                    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                }
                Unread::Interrupt => self.interrupted.store(true, Ordering::Relaxed),
            }
            return Err(OutputError::Failed);
        }
        if self.broken {
            Err(OutputError::BrokenPipe)
        } else {
            Ok(())
        }
    }
    fn wait(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

#[test]
fn connection_add_retries_the_same_claim_and_address_override_preserves_the_pin() {
    let mut fixture = Fixture::new();
    fixture
        .network
        .fail_submit_once
        .store(true, Ordering::Relaxed);
    let command = MachineCommand::Add {
        name: Some("penguin".into()),
        trust: true,
        address: Some("Public.EXAMPLE:9443".into()),
    };
    let output = fixture.run(&command);
    assert_eq!(output.exit, 0, "{}", output.envelope);
    let records = fixture.store.load().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].endpoint, "quic://public.example:9443");
    assert_eq!(records[0].paired.pin, pin());
    assert_eq!(fixture.io.events.len(), 1);
    assert_eq!(fixture.io.events[0].data.code, "000000");
    let mut golden = output.envelope.clone();
    assert_eq!(
        golden["data"]["machine"]["route"].as_str().unwrap().len(),
        67
    );
    golden["data"]["machine"]["route"] = format!("id:{}", "ab".repeat(32)).into();
    contract::golden::assert_golden("machine_add", &golden);
    contract::golden::assert_golden("machine_add_comparison", &fixture.io.events[0]);
    let claims = fixture.network.submits.lock().unwrap();
    assert_eq!(claims.len(), 2);
    assert_eq!(claims[0], claims[1]);
    assert!(fixture.store.pending_enrollments().unwrap().is_empty());
    assert_eq!(fixture.credentials.values.lock().unwrap().len(), 1);
}

#[test]
fn interrupted_join_cancels_only_its_retained_claim_or_reports_unconfirmed() {
    for cancellation_fails in [false, true] {
        let mut fixture = Fixture::new();
        fixture
            .network
            .interrupt_finish
            .store(true, Ordering::Relaxed);
        fixture
            .network
            .fail_cancel
            .store(cancellation_fails, Ordering::Relaxed);
        let output = fixture.run(&add("penguin"));
        assert_eq!(
            output.exit,
            if cancellation_fails { 7 } else { 130 },
            "{}",
            output.envelope
        );
        assert!(fixture.store.load().unwrap().is_empty());
        assert_eq!(
            *fixture.network.cancels.lock().unwrap(),
            *fixture.network.submits.lock().unwrap()
        );
        assert_eq!(
            fixture.store.pending_enrollments().unwrap().len(),
            usize::from(cancellation_fails)
        );
        assert_eq!(
            fixture.credentials.values.lock().unwrap().len(),
            usize::from(cancellation_fails)
        );
        if cancellation_fails {
            fixture.network.fail_cancel.store(false, Ordering::Relaxed);
            let client = PairingClient {
                store: &fixture.store,
                credentials: &fixture.provider(),
                network: &fixture.network,
            };
            assert_eq!(
                client.recover(Instant::now() + Duration::from_secs(1)),
                Ok(0)
            );
            assert!(fixture.credentials.values.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn remove_requires_the_exact_unexpired_record_then_keeps_offline_revocation_pending() {
    let mut fixture = Fixture::new();
    let saved = fixture.insert(1, "penguin");
    let preview = fixture.run(&MachineCommand::Remove {
        name: saved.name.clone(),
        confirm: None,
    });
    assert_eq!(preview.exit, 3);
    let token = preview.envelope["data"]["confirmation"]["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        fixture.store.load().unwrap().as_slice(),
        std::slice::from_ref(&saved)
    );
    assert!(fixture.network.revocations.lock().unwrap().is_empty());
    fixture
        .network
        .fail_revocation
        .store(true, Ordering::Relaxed);
    let removed = fixture.run(&MachineCommand::Remove {
        name: saved.name.clone(),
        confirm: Some(token),
    });
    assert_eq!(removed.exit, 0);
    assert_eq!(removed.envelope["data"]["revocation"], "pending");
    assert!(fixture.store.load().unwrap().is_empty());
    assert!(
        fixture
            .credentials
            .values
            .lock()
            .unwrap()
            .contains_key(&saved.credential)
    );
    let attempts = fixture.network.revocations.lock().unwrap().len();
    let listed = fixture.run(&MachineCommand::List);
    assert_eq!(
        listed.envelope["data"]["machines"][0]["unpair_pending"],
        true
    );
    assert_eq!(
        fixture.network.revocations.lock().unwrap().len(),
        attempts,
        "list is passive"
    );
    fixture
        .network
        .fail_revocation
        .store(false, Ordering::Relaxed);
    let other = fixture.insert(2, "other");
    let preview = transaction(&fixture.store)
        .preview_remove(&other.name, unix_now().unwrap())
        .unwrap();
    let output = fixture.run(&MachineCommand::Remove {
        name: other.name,
        confirm: Some(format!("c1-{}", hex(&preview.token))),
    });
    assert_eq!(output.exit, 0);
    assert!(fixture.store.pending().unwrap().is_empty());
    assert!(fixture.credentials.values.lock().unwrap().is_empty());
}

#[test]
fn stale_and_expired_removal_tokens_change_nothing() {
    let mut fixture = Fixture::new();
    let saved = fixture.insert(1, "penguin");
    let preview = transaction(&fixture.store)
        .preview_remove(&saved.name, 1)
        .unwrap();
    let output = fixture.run(&MachineCommand::Remove {
        name: saved.name.clone(),
        confirm: Some(format!("c1-{}", hex(&preview.token))),
    });
    assert_eq!(output.envelope["error"]["code"], "changed");
    let preview = transaction(&fixture.store)
        .preview_remove(&saved.name, unix_now().unwrap())
        .unwrap();
    transaction(&fixture.store)
        .commit_guarded(|rows| {
            rows[0].endpoint = "quic://new.example:9443".into();
            Ok(())
        })
        .unwrap();
    let output = fixture.run(&MachineCommand::Remove {
        name: saved.name,
        confirm: Some(format!("c1-{}", hex(&preview.token))),
    });
    assert_eq!(output.envelope["error"]["code"], "changed");
    assert_eq!(fixture.store.load().unwrap().len(), 1);
    assert!(fixture.store.pending().unwrap().is_empty());
    assert!(fixture.network.revocations.lock().unwrap().is_empty());
}

#[test]
fn list_never_constructs_a_credential_store_or_opens_a_connection() {
    for (kind, golden) in [
        (StoreKind::Keychain, "machine_list_keychain"),
        (StoreKind::SecretService, "machine_list_secret_service"),
    ] {
        let mut fixture = Fixture::new();
        fixture.insert(1, "penguin");
        transaction(&fixture.store)
            .commit_guarded(|rows| {
                rows[0].credential_store = kind;
                Ok(())
            })
            .unwrap();
        let provider = Provider {
            store: fixture.credentials.clone(),
            calls: AtomicUsize::new(0),
            unavailable: true,
        };
        let output = Connections {
            identity: "spaceterm-development",
            global: &global(),
            store: &fixture.store,
            credentials: &provider,
            held: &NoHeld,
            network: &fixture.network,
            io: &mut fixture.io,
        }
        .run(&MachineCommand::List);
        assert_eq!(output.exit, 0);
        assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
        assert!(fixture.network.submits.lock().unwrap().is_empty());
        assert!(fixture.network.revocations.lock().unwrap().is_empty());
        assert_eq!(output.envelope["data"]["machines"][0]["name"], "penguin");
        contract::golden::assert_golden(golden, &output.envelope);
    }
}

#[test]
fn no_store_and_locked_no_input_paths_have_bounded_errors_and_no_plaintext() {
    for unavailable in [false, true] {
        let mut fixture = Fixture::new();
        fixture.credentials.locked.store(true, Ordering::Relaxed);
        let provider = Provider {
            store: fixture.credentials.clone(),
            calls: AtomicUsize::new(0),
            unavailable,
        };
        let output = Connections {
            identity: "spaceterm-development",
            global: &global(),
            store: &fixture.store,
            credentials: &provider,
            held: &NoHeld,
            network: &fixture.network,
            io: &mut fixture.io,
        }
        .run(&add("penguin"));
        assert_eq!(output.exit, if unavailable { 5 } else { 3 });
        assert_eq!(
            output.envelope["error"]["code"],
            if unavailable {
                "credential_unavailable"
            } else {
                "credential_interaction_required"
            }
        );
        assert!(!output.envelope.to_string().contains(&invitation()));
        assert!(fixture.network.submits.lock().unwrap().is_empty());
        assert!(fixture.credentials.values.lock().unwrap().is_empty());
        assert!(
            fixture
                .credentials
                .reads
                .lock()
                .unwrap()
                .iter()
                .all(|interaction| *interaction == Interaction::Quiet)
        );
        if !unavailable {
            let bytes = std::fs::read(fixture.store_path()).unwrap();
            assert!(
                !bytes
                    .windows(invitation().len())
                    .any(|part| part == invitation().as_bytes())
            );
            let secret = fixture.credentials.attempted.lock().unwrap();
            assert!(!secret.is_empty());
            assert!(
                !bytes
                    .windows(secret.len())
                    .any(|part| part == secret.as_slice())
            );
        }
    }
}
impl Fixture {
    fn store_path(&self) -> PathBuf {
        self.root.join("core/clients/cli/connections.json")
    }
}

#[test]
fn invalid_usage_and_missing_consent_precede_every_effect_and_never_echo_input() {
    for command in [
        MachineCommand::Add {
            name: Some("local".into()),
            trust: true,
            address: None,
        },
        MachineCommand::Add {
            name: None,
            trust: true,
            address: Some("private-invalid-address/path".into()),
        },
        MachineCommand::Add {
            name: None,
            trust: false,
            address: None,
        },
        MachineCommand::Remove {
            name: "penguin".into(),
            confirm: Some("private-invalid-token".into()),
        },
    ] {
        let mut fixture = Fixture::new();
        let output = fixture.run(&command);
        assert!([2, 3].contains(&output.exit));
        assert_eq!(fixture.io.reads, 0);
        assert!(!fixture.store_path().exists());
        assert!(!output.envelope.to_string().contains("private-invalid"));
    }
}

/// A Comparison Code nobody reads ends the join with what ended the wait, and withdraws its claim.
#[test]
fn an_unread_comparison_code_reports_the_timeout_or_the_interruption() {
    for (unread, cancellation_fails, exit) in [
        (Unread::Deadline, false, 6),
        (Unread::Interrupt, false, 130),
        (Unread::Deadline, true, 7),
    ] {
        let mut fixture = Fixture::new();
        fixture.io.unread = Some(unread);
        fixture
            .network
            .fail_cancel
            .store(cancellation_fails, Ordering::Relaxed);
        let output = fixture.run_with(
            &add("penguin"),
            Global {
                timeout: Some(Duration::from_secs(2)),
                ..global()
            },
        );
        assert_eq!(output.exit, exit, "{}", output.envelope);
        assert_eq!(fixture.io.events.len(), 1);
        assert!(fixture.store.load().unwrap().is_empty());
        assert_eq!(
            *fixture.network.cancels.lock().unwrap(),
            *fixture.network.submits.lock().unwrap()
        );
    }
}

#[test]
fn a_broken_comparison_pipe_cancels_the_unfinished_join_and_exits_silently() {
    let mut fixture = Fixture::new();
    fixture.io.broken = true;
    let output = fixture.run(&add("penguin"));
    assert_eq!(output.exit, 141);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    assert_eq!(
        output.render((&global()).into(), &mut stdout, &mut stderr),
        141
    );
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
    assert!(fixture.store.pending_enrollments().unwrap().is_empty());
    assert!(fixture.credentials.values.lock().unwrap().is_empty());
}

#[test]
fn machine_selection_is_local_without_state_and_remote_prefix_ambiguity_stays_in_data() {
    let fixture = Fixture::new();
    assert_eq!(
        route::selected(Some("local"), Some("penguin")).unwrap(),
        "local"
    );
    assert_eq!(route::selected(None, Some("penguin")).unwrap(), "penguin");
    assert!(
        route::resolve("local", &fixture.store)
            .unwrap_or_else(|_| panic!("local must not read storage"))
            .is_local()
    );
    assert!(!fixture.store_path().exists());
    let mut first = fixture.insert(1, "private-first-label");
    let mut second = fixture.insert(2, "private-second-label");
    first.route = [0xaa; 32];
    second.route = [0xaa; 32];
    second.route[31] = 1;
    transaction(&fixture.store)
        .commit_guarded(|rows| {
            *rows = vec![first, second];
            Ok(())
        })
        .unwrap();
    let error = route::resolve("id:aaaaaa", &fixture.store).err().unwrap();
    assert_eq!(error.failure.code, Code::AmbiguousTarget);
    assert_eq!(error.data.candidates.len(), 2);
    let envelope = Envelope::error("list", None, error.failure, error.data);
    let json = serde_json::to_value(envelope).unwrap();
    assert!(!json["error"].to_string().contains("private-"));
    assert!(json["data"].to_string().contains("private-first-label"));
    let selected = route::resolve("private-second-label", &fixture.store)
        .unwrap_or_else(|_| panic!("exact saved name"));
    assert_eq!(selected.reference(&[0; 32]).id, hex(&pin().core));
}

#[test]
fn confirmed_removal_has_the_frozen_envelope() {
    let mut fixture = Fixture::new();
    let connection = fixture.insert(1, "penguin");
    let preview = transaction(&fixture.store)
        .preview_remove(&connection.name, unix_now().unwrap())
        .unwrap();
    let output = fixture.run(&MachineCommand::Remove {
        name: connection.name,
        confirm: Some(format!("c1-{}", hex(&preview.token))),
    });
    assert_eq!(output.exit, 0);
    contract::golden::assert_golden("machine_remove", &output.envelope);
}

#[test]
fn a_live_join_is_skipped_by_recovery_and_a_published_join_is_never_cancelled() {
    let fixture = Fixture::new();
    let invitation = Invitation::parse(&invitation()).unwrap();
    let first = PairingClient {
        store: &fixture.store,
        credentials: &fixture.provider(),
        network: &fixture.network,
    };
    let second = PairingClient {
        store: &fixture.store,
        credentials: &fixture.provider(),
        network: &fixture.network,
    };
    let mut join = first
        .begin(
            &invitation,
            "penguin".into(),
            "Fixture CLI".into(),
            Instant::now() + Duration::from_secs(5),
            &|| false,
        )
        .unwrap();
    join.submit(&|| false).unwrap();
    assert_eq!(
        second.recover(Instant::now() + Duration::from_secs(1)),
        Ok(0)
    );
    assert!(fixture.network.cancels.lock().unwrap().is_empty());
    join.finish(&|| false).unwrap().unwrap();
    drop(join);
    assert_eq!(
        second.recover(Instant::now() + Duration::from_secs(1)),
        Ok(0)
    );
    assert!(fixture.network.cancels.lock().unwrap().is_empty());
    assert_eq!(fixture.store.load().unwrap().len(), 1);
}

#[test]
fn connection_process_add() {
    let Some(root) = std::env::var_os("SPACETERM_TEST_CONNECTION_ROOT") else {
        return;
    };
    let name = std::env::var("SPACETERM_TEST_CONNECTION_NAME").unwrap();
    let mut fixture = Fixture::new();
    let root = PathBuf::from(root);
    fixture.store = spaceterm_core::native_client::connection_store(root.join("core/clients/cli"));
    fixture.network.barrier = Some((root, name.clone()));
    let output = fixture.run(&add(&name));
    assert_eq!(output.exit, 0, "{}", output.envelope);
}

#[test]
fn concurrent_connection_add_processes_preserve_the_desktop_fixture() {
    let fixture = Fixture::new();
    let bytes = include_bytes!("../../../spaceterm-client/tests/fixtures/desktop-connections.json");
    let document: connections::records::Document = serde_json::from_slice(bytes).unwrap();
    assert_eq!(document.routes.len(), 1);
    let desktop = fixture.root.join("direct-device-connections.json");
    std::fs::write(&desktop, bytes).unwrap();
    let mut children = Vec::new();
    for name in ["first", "second"] {
        children.push(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "connection::tests::connection_process_add",
                    "--nocapture",
                ])
                .env("SPACETERM_TEST_CONNECTION_ROOT", &fixture.root)
                .env("SPACETERM_TEST_CONNECTION_NAME", name)
                .spawn()
                .unwrap(),
        );
    }
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    let rows = fixture.store.load().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| row.name == "first"));
    assert!(rows.iter().any(|row| row.name == "second"));
    assert_eq!(std::fs::read(&desktop).unwrap(), bytes);
    assert!(fixture.store.pending_enrollments().unwrap().is_empty());
}

#[test]
fn interruption_after_enrollment_cancels_before_publishing_the_saved_connection() {
    let mut fixture = Fixture::new();
    fixture
        .network
        .interrupt_success
        .store(true, Ordering::Relaxed);
    let output = fixture.run(&add("penguin"));
    assert_eq!(output.exit, 130);
    assert_eq!(output.envelope["error"]["code"], "interrupted");
    assert!(fixture.store.load().unwrap().is_empty());
    assert!(fixture.store.pending_enrollments().unwrap().is_empty());
    assert_eq!(fixture.network.cancels.lock().unwrap().len(), 1);
    assert!(fixture.credentials.values.lock().unwrap().is_empty());
}

#[test]
fn rename_has_frozen_text_and_json_results_without_credential_access() {
    for (old, new, golden, exit) in [
        ("penguin", "lab", "machine_rename", 0),
        ("penguin", "other", "machine_rename_name_taken", 2),
        ("missing-private-name", "lab", "machine_rename_not_found", 4),
    ] {
        let mut fixture = Fixture::new();
        let mut expected = fixture.insert(1, "penguin");
        fixture.insert(2, "other");
        let before = std::fs::read(fixture.store_path()).unwrap();
        let provider = Provider {
            store: fixture.credentials.clone(),
            calls: AtomicUsize::new(0),
            unavailable: true,
        };
        let output = Connections {
            identity: "spaceterm-development",
            global: &global(),
            store: &fixture.store,
            credentials: &provider,
            held: &NoHeld,
            network: &fixture.network,
            io: &mut fixture.io,
        }
        .run(&MachineCommand::Rename {
            old: old.into(),
            new: new.into(),
        });
        assert_eq!(output.exit, exit);
        assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
        assert!(fixture.credentials.reads.lock().unwrap().is_empty());
        assert!(fixture.network.submits.lock().unwrap().is_empty());
        assert!(fixture.network.revocations.lock().unwrap().is_empty());
        contract::golden::assert_golden(golden, &output.envelope);
        let mut json = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(
            output.render((&global()).into(), &mut json, &mut stderr),
            exit
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&json).unwrap(),
            output.envelope
        );
        assert!(stderr.is_empty());
        let mut text = Vec::new();
        let mut mode = global();
        mode.json = false;
        assert_eq!(output.render((&mode).into(), &mut text, &mut stderr), exit);
        if exit == 0 {
            assert_eq!(text, b"Renamed penguin to lab.\n");
            assert!(stderr.is_empty());
            expected.name = "lab".into();
            assert_eq!(fixture.store.load().unwrap()[0], expected);
            let listed = fixture.run(&MachineCommand::List);
            assert_eq!(listed.envelope["data"]["machines"][0]["name"], "lab");
        } else {
            assert!(text.is_empty());
            assert_eq!(
                stderr,
                if exit == 2 {
                    b"error: Invalid arguments. See --help. (invalid_arguments)\nargument: <NEW>\n"
                        .as_slice()
                } else {
                    b"error: No machine matches. (not_found)\n".as_slice()
                }
            );
            assert_eq!(std::fs::read(fixture.store_path()).unwrap(), before);
        }
    }
}

#[test]
fn renamed_pairing_keeps_its_identity_pin_and_valid_credential() {
    use ring::signature::{ED25519, Ed25519KeyPair, UnparsedPublicKey};
    let mut fixture = Fixture::new();
    let saved = fixture.insert(1, "penguin");
    let credential = fixture
        .credentials
        .read(&saved.credential, Interaction::Quiet)
        .unwrap()
        .unwrap();
    let public = DeviceCredential::from_bytes(&credential)
        .unwrap()
        .public_key()
        .unwrap();
    let output = fixture.run(&MachineCommand::Rename {
        old: "penguin".into(),
        new: "lab".into(),
    });
    assert_eq!(output.exit, 0);
    assert!(route::resolve("penguin", &fixture.store).is_err());
    let route::Route::Paired(renamed) = route::resolve("lab", &fixture.store).unwrap() else {
        panic!("paired route")
    };
    assert_eq!(renamed.route, saved.route);
    assert_eq!(renamed.paired, saved.paired);
    assert_eq!(renamed.credential, saved.credential);
    let secret = fixture
        .credentials
        .read(&renamed.credential, Interaction::Quiet)
        .unwrap()
        .unwrap();
    // The existing pairing's public key still accepts proof from the retained credential.
    let challenge = b"rename-pairing-authentication-challenge";
    let proof = Ed25519KeyPair::from_pkcs8(&secret).unwrap().sign(challenge);
    UnparsedPublicKey::new(&ED25519, public)
        .verify(challenge, proof.as_ref())
        .unwrap();
    assert_eq!(fixture.credentials.values.lock().unwrap().len(), 1);
}

#[test]
fn rename_rejects_invalid_names_remote_routes_and_interruption_before_effects() {
    for (old, new, global, interrupted, exit, argument) in [
        ("local", "lab", global(), false, 2, Some("<OLD>")),
        ("penguin", "local", global(), false, 2, Some("<NEW>")),
        ("penguin", "", global(), false, 2, Some("<NEW>")),
        (
            "penguin",
            "private\nname",
            global(),
            false,
            2,
            Some("<NEW>"),
        ),
        (
            "penguin",
            "lab",
            Global {
                machine: Some("remote".into()),
                ..global()
            },
            false,
            2,
            Some("--machine"),
        ),
        ("penguin", "lab", global(), true, 130, None),
    ] {
        let mut fixture = Fixture::new();
        fixture.io.interrupted.store(interrupted, Ordering::Relaxed);
        let output = fixture.run_with(
            &MachineCommand::Rename {
                old: old.into(),
                new: new.into(),
            },
            global,
        );
        assert_eq!(output.exit, exit);
        if let Some(argument) = argument {
            assert_eq!(output.envelope["error"]["details"]["argument"], argument);
        }
        assert!(!fixture.store_path().exists());
        assert!(fixture.credentials.values.lock().unwrap().is_empty());
        assert!(!output.envelope.to_string().contains("private"));
    }
}

#[test]
fn contended_connection_commands_time_out_without_late_store_writes() {
    for command in [
        MachineCommand::Rename {
            old: "penguin".into(),
            new: "lab".into(),
        },
        MachineCommand::Remove {
            name: "penguin".into(),
            confirm: None,
        },
        MachineCommand::Remove {
            name: "penguin".into(),
            confirm: Some(String::new()),
        },
        add("lab"),
    ] {
        let mut fixture = Fixture::new();
        fixture.insert(1, "penguin");
        let command = match command {
            MachineCommand::Remove {
                name,
                confirm: Some(_),
            } => {
                let preview = transaction(&fixture.store)
                    .preview_remove(&name, unix_now().unwrap())
                    .unwrap();
                MachineCommand::Remove {
                    name,
                    confirm: Some(format!("c1-{}", hex(&preview.token))),
                }
            }
            other => other,
        };
        let before = std::fs::read(fixture.store_path()).unwrap();
        let directory =
            spaceterm_core::Directory::open(fixture.store_path().parent().unwrap(), false).unwrap();
        let lock = directory.lock("connections.lock", false).unwrap();
        let holder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            drop(lock);
        });
        let started = Instant::now();
        let output = fixture.run_with(
            &command,
            Global {
                timeout: Some(Duration::from_secs(1)),
                ..global()
            },
        );
        let elapsed = started.elapsed();
        let during = std::fs::read(fixture.store_path()).unwrap();
        holder.join().unwrap();
        assert_eq!(output.exit, 6, "{}", output.envelope);
        assert!(
            elapsed < Duration::from_millis(1800),
            "lock wait exceeded deadline: {elapsed:?}"
        );
        assert_eq!(during, before);
        assert_eq!(std::fs::read(fixture.store_path()).unwrap(), before);
        assert!(fixture.network.submits.lock().unwrap().is_empty());
        assert!(fixture.network.revocations.lock().unwrap().is_empty());
    }
}

#[test]
fn contended_rename_observes_cancellation_without_a_late_write() {
    let mut fixture = Fixture::new();
    fixture.insert(1, "penguin");
    let before = std::fs::read(fixture.store_path()).unwrap();
    let directory =
        spaceterm_core::Directory::open(fixture.store_path().parent().unwrap(), false).unwrap();
    let lock = directory.lock("connections.lock", false).unwrap();
    let interrupted = fixture.io.interrupted.clone();
    let holder = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        interrupted.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(400));
        drop(lock);
    });
    let output = fixture.run(&MachineCommand::Rename {
        old: "penguin".into(),
        new: "lab".into(),
    });
    let during = std::fs::read(fixture.store_path()).unwrap();
    holder.join().unwrap();
    assert_eq!(output.exit, 130);
    assert_eq!(during, before);
    assert_eq!(std::fs::read(fixture.store_path()).unwrap(), before);
}

struct ChangingProvider {
    native: Arc<Credentials>,
    files: Arc<Credentials>,
    native_available: AtomicBool,
}
impl ChangingProvider {
    fn new(native_available: bool) -> Self {
        Self {
            native: Arc::new(Credentials::default()),
            files: Arc::new(Credentials::default()),
            native_available: AtomicBool::new(native_available),
        }
    }
}
impl CredentialProvider for ChangingProvider {
    fn select(&self) -> Result<SelectedCredentials, CredentialError> {
        if self.native_available.load(Ordering::Relaxed) {
            Ok((StoreKind::Keychain, self.native.clone()))
        } else {
            Ok((StoreKind::PrivateFile, self.files.clone()))
        }
    }
    fn open(&self, kind: StoreKind) -> Result<Arc<dyn CredentialStore>, CredentialError> {
        match kind {
            StoreKind::PrivateFile => Ok(self.files.clone()),
            StoreKind::Keychain if self.native_available.load(Ordering::Relaxed) => {
                Ok(self.native.clone())
            }
            _ => Err(CredentialError::Unavailable),
        }
    }
}

fn using_provider(
    fixture: &mut Fixture,
    provider: &dyn CredentialProvider,
    command: &MachineCommand,
) -> CommandOutput {
    Connections {
        identity: "spaceterm-development",
        global: &global(),
        store: &fixture.store,
        credentials: provider,
        held: &NoHeld,
        network: &fixture.network,
        io: &mut fixture.io,
    }
    .run(command)
}

#[test]
fn file_pairing_still_reads_and_revokes_after_native_becomes_available() {
    let mut fixture = Fixture::new();
    let provider = ChangingProvider::new(false);
    assert_eq!(
        using_provider(&mut fixture, &provider, &add("file-pairing")).exit,
        0
    );
    let saved = fixture.store.load().unwrap().pop().unwrap();
    provider.native_available.store(true, Ordering::Relaxed);
    assert_eq!(saved.credential_store, StoreKind::PrivateFile);
    let store = provider.open(saved.credential_store).unwrap();
    assert!(
        store
            .read(&saved.credential, Interaction::Quiet)
            .unwrap()
            .is_some()
    );
    let preview = transaction(&fixture.store)
        .preview_remove(&saved.name, unix_now().unwrap())
        .unwrap();
    let removed = using_provider(
        &mut fixture,
        &provider,
        &MachineCommand::Remove {
            name: saved.name.clone(),
            confirm: Some(format!("c1-{}", hex(&preview.token))),
        },
    );
    assert_eq!(removed.envelope["data"]["revocation"], "confirmed");
    assert!(provider.files.values.lock().unwrap().is_empty());
    assert!(provider.native.reads.lock().unwrap().is_empty());
}

#[test]
fn native_pairing_never_reads_or_removes_a_file_secret_when_native_disappears() {
    let mut fixture = Fixture::new();
    let provider = ChangingProvider::new(true);
    assert_eq!(
        using_provider(&mut fixture, &provider, &add("native-pairing")).exit,
        0
    );
    let saved = fixture.store.load().unwrap().pop().unwrap();
    // An identical file item must grant no authority for this native-backed record.
    let secret = provider.native.values.lock().unwrap()[&saved.credential].clone();
    provider.files.insert(&saved.credential, &secret).unwrap();
    provider.native_available.store(false, Ordering::Relaxed);
    assert_eq!(saved.credential_store, StoreKind::Keychain);
    assert!(matches!(
        provider
            .open(saved.credential_store)
            .and_then(|store| store.read(&saved.credential, Interaction::Quiet)),
        Err(CredentialError::Unavailable)
    ));
    let preview = transaction(&fixture.store)
        .preview_remove(&saved.name, unix_now().unwrap())
        .unwrap();
    let removed = using_provider(
        &mut fixture,
        &provider,
        &MachineCommand::Remove {
            name: saved.name.clone(),
            confirm: Some(format!("c1-{}", hex(&preview.token))),
        },
    );
    assert_eq!(removed.envelope["data"]["revocation"], "pending");
    assert!(provider.files.reads.lock().unwrap().is_empty());
    assert!(
        provider
            .files
            .values
            .lock()
            .unwrap()
            .contains_key(&saved.credential)
    );
    assert!(fixture.network.revocations.lock().unwrap().is_empty());
}

#[test]
fn unfinished_file_enrollment_cleans_up_after_native_becomes_available() {
    let mut fixture = Fixture::new();
    let provider = ChangingProvider::new(false);
    fixture
        .network
        .interrupt_finish
        .store(true, Ordering::Relaxed);
    fixture.network.fail_cancel.store(true, Ordering::Relaxed);
    assert_eq!(
        using_provider(&mut fixture, &provider, &add("unfinished-file")).exit,
        7
    );
    let pending = fixture.store.pending_enrollments().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].credential_store, StoreKind::PrivateFile);
    provider.native_available.store(true, Ordering::Relaxed);
    fixture.network.fail_cancel.store(false, Ordering::Relaxed);
    let client = PairingClient {
        store: &fixture.store,
        credentials: &provider,
        network: &fixture.network,
    };
    assert_eq!(
        client.recover(Instant::now() + Duration::from_secs(1)),
        Ok(0)
    );
    assert!(fixture.store.pending_enrollments().unwrap().is_empty());
    assert!(provider.files.values.lock().unwrap().is_empty());
    assert!(provider.native.reads.lock().unwrap().is_empty());
}

/// ADR 0029: an invitation from another edition is refused as `identity_mismatch` before any
/// credential or network access.
#[test]
fn another_editions_invitation_is_an_identity_mismatch() {
    let mut fixture = Fixture::new();
    let provider = fixture.provider();
    let output = Connections {
        identity: "spaceterm-preflight",
        global: &global(),
        store: &fixture.store,
        credentials: &provider,
        held: &NoHeld,
        network: &fixture.network,
        io: &mut fixture.io,
    }
    .run(&add("penguin"));
    assert_eq!(output.envelope["error"]["code"], "identity_mismatch");
    assert_eq!(output.exit, 4);
    assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
    assert!(fixture.network.submits.lock().unwrap().is_empty());
}
