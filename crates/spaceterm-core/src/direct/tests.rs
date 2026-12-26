use super::*;
use crate::connection::io::{Waker, spawn_link};
use crate::connection::link::{CoreLink, LinkError, RequestError};
use crate::connection::outbox::Outbox;
use crate::connection::quic::{QuicListener, QuicStream};
use crate::connection::service::{Dispatch, PaneService, Peer, SharedPaneService};
use crate::connection::sync::SyncWorker;
use crate::connection::unix::UnixCarrier;
use crate::protocol::{EffectDone, Input, Operation, Refusal, ReplyBody, RequestId, View};
use client::Messages;
use std::{
    net::UdpSocket,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// A service that refuses every operation.
pub(crate) struct Refusing;
impl PaneService for Refusing {
    fn admitted(&mut self, _: &Peer, _: ClientName, _: Outbox) {}
    fn request(&mut self, _: &Peer, _: RequestId, _: Operation) -> Dispatch {
        Dispatch::reply(Err(Refusal::Unsupported))
    }
    fn input(&mut self, _: &Peer, _: Input) {}
    fn view(&mut self, _: &Peer, _: View) {}
    fn effect_done(&mut self, _: &Peer, _: EffectDone) {}
    fn acknowledge(&mut self, _: &Peer, _: u64) {}
    fn disconnected(&mut self, _: &Peer) {}
    fn shutdown(&mut self) -> Result<(), CoreError> {
        Ok(())
    }
}

pub(crate) fn service(service: impl PaneService + 'static) -> SharedPaneService {
    Arc::new(Mutex::new(Box::new(service)))
}

/// Severs nothing, for registrations a test only inspects.
pub(crate) struct Quiet;
impl crate::connection::registry::Sever for Quiet {
    fn sever(&self) {}
    fn cut_off(&self) {}
}

/// Accepts the next QUIC connection of `state`'s listener and completes its handshake, for tests
/// that play the server's side of the pairing exchange by hand.
pub(crate) fn accept_raw(state: &host::Shared) -> QuicStream {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        if let Some((stream, _generation)) = state.lock().unwrap().accept() {
            break stream;
        }
        assert!(Instant::now() < deadline, "QUIC accept deadline");
        std::thread::sleep(Duration::from_millis(2));
    };
    stream.handshake(deadline).unwrap();
    stream
}

/// A listener of `state`'s certificate on a free loopback port, outside its policy.
pub(crate) fn listener(state: &host::Shared) -> (QuicListener, String) {
    let config = {
        let state = state.lock().unwrap();
        let (certificate, key) = state.certificate();
        quic::server_config(certificate, key).unwrap()
    };
    let listener = loopback_listener(config);
    let endpoint = format!("quic://{}", listener.address());
    (listener, endpoint)
}

/// A listener bound once to an OS-selected loopback port.
fn loopback_listener(config: Arc<noq_proto::ServerConfig>) -> QuicListener {
    QuicListener::bind("127.0.0.1:0".parse().unwrap(), config).unwrap()
}

/// Accepts the next connection of a test listener and completes its handshake.
pub(crate) fn accept_from(listener: &QuicListener) -> QuicStream {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        if let Some(stream) = listener.accept() {
            break stream;
        }
        assert!(Instant::now() < deadline, "QUIC accept deadline");
        std::thread::sleep(Duration::from_millis(2));
    };
    stream.handshake(deadline).unwrap();
    stream
}

/// Answers the next connection's pairing exchange as SpaceTerm Core does, then never answers its
/// admission, like a work lane that stalls once its route authenticated. The connection stays
/// open until `release` sends or hangs up.
#[cfg(feature = "client")]
pub(crate) fn authenticate_then_stall(
    state: &host::Shared,
    release: std::sync::mpsc::Receiver<()>,
) -> std::thread::JoinHandle<()> {
    let state = Arc::clone(state);
    std::thread::spawn(move || {
        let mut ws = accept_raw(&state);
        let challenge = state.lock().unwrap().challenge().unwrap();
        ws.send(&challenge).unwrap();
        let authentication: wire::Authentication = ws.receive().unwrap();
        let answer = state
            .lock()
            .unwrap()
            .authenticate(&challenge, &authentication);
        assert!(matches!(answer, Ok(wire::Answer::Connected)));
        ws.send(&answer).unwrap();
        let _ = release.recv_timeout(Duration::from_secs(10));
        drop(ws);
    })
}

/// Admits an authenticated connection as `client` and starts its link.
pub(crate) fn admitted(
    connection: DirectConnection,
    client: &[u8; 32],
    name: &str,
    _paired: &PairedDevice,
) -> Result<CoreLink, CoreError> {
    let (carrier, _) = connection.admit((client, &name.into()))?;
    Ok(spawn_link(carrier, Arc::new(|_| {})).unwrap())
}

/// Connects and admits a paired device under its own client identity.
pub(crate) fn connect(
    endpoint: &str,
    paired: &PairedDevice,
    credential: &DeviceCredential,
) -> CoreLink {
    let connection = DirectConnection::connect(endpoint, paired, credential).unwrap();
    admitted(connection, &paired.client, "Test", paired).unwrap()
}

pub(crate) fn request(link: &CoreLink, operation: Operation) -> Result<ReplyBody, RequestError> {
    link.request(operation).map_err(RequestError::Link)?.wait()
}

pub(crate) fn manage(
    link: &CoreLink,
    management: Management,
) -> Result<ManagementReply, DirectError> {
    match request(link, Operation::Direct(management)) {
        Ok(ReplyBody::Direct(reply)) => reply,
        other => panic!("unexpected reply {other:?}"),
    }
}

/// Waits until the server ends `link`, and returns why.
pub(crate) fn ended(link: &CoreLink) -> LinkError {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let crate::connection::link::Health::Closed(error) = link.health() {
            return error;
        }
        assert!(Instant::now() < deadline, "the server kept the connection");
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub(crate) struct Fixture {
    root: std::path::PathBuf,
    pub(crate) paths: crate::host::Paths,
    pub(crate) state: host::Shared,
}
impl Fixture {
    pub(crate) fn new() -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-direct-{}",
            u128::from_be_bytes(crypto::random().unwrap()[..16].try_into().unwrap())
        ));
        let paths = crate::host::Paths {
            identity: "spaceterm-development".into(),
            data: root.join("data"),
            state: root.join("state"),
            runtime: root.join("runtime"),
        };
        crate::storage::Directory::open(&paths.data, true)
            .unwrap()
            .read_or_create()
            .unwrap();
        let state = host::State::open(&paths).unwrap();
        Self { root, paths, state }
    }
    pub(crate) fn management(&self, request: Management) -> Result<ManagementReply, DirectError> {
        self.state
            .lock()
            .unwrap()
            .manage(None, request)
            .map(|v| v.0)
    }
    pub(crate) fn enable(&self) {
        self.listen_at(std::net::Ipv4Addr::LOCALHOST.into());
    }
    /// Enables Network Access using a listener already bound to an OS-selected port.
    pub(crate) fn listen_at(&self, ip: std::net::IpAddr) -> std::net::SocketAddr {
        let policy = host::tests::reserve_policy(&self.state, ip);
        let address = policy.bind;
        let ManagementReply::Status(status) = self
            .management(Management::SetPolicy {
                enabled: true,
                policy: Some(policy),
            })
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(status.listener, ListenerState::Listening { addr: address });
        address
    }
    pub(super) fn invite(&self) -> Invitation {
        let ManagementReply::Invitation(text) = self
            .management(Management::Invite { advertise: None })
            .unwrap()
        else {
            panic!()
        };
        Invitation::parse(&text).unwrap()
    }
    pub(super) fn authenticate(
        &self,
        credential: &DeviceCredential,
        action: wire::Action,
    ) -> Result<wire::Answer, DirectError> {
        let mut state = self.state.lock().unwrap();
        let challenge = state.challenge().unwrap();
        let proof = crypto::sign(
            credential.expose_bytes(),
            &wire::transcript("device", &challenge.pin, &challenge.nonce, &action).unwrap(),
        )
        .unwrap();
        state.authenticate(&challenge, &wire::Authentication { action, proof })
    }
    pub(super) fn claim(
        &self,
        invitation: &Invitation,
        credential: &DeviceCredential,
    ) -> PairingClaim {
        let answer = self
            .authenticate(
                credential,
                wire::Action::Claim {
                    id: Enrollment::prepare(invitation, "Test device".into(), credential)
                        .unwrap()
                        .claim_id(),
                    token: invitation.payload.token,
                    key: crypto::public(credential.expose_bytes()).unwrap(),
                    name: "Test device".into(),
                },
            )
            .unwrap();
        let wire::Answer::Claim(claim) = answer else {
            panic!()
        };
        let ManagementReply::Claims(claims) = self
            .management(Management::Claims { invitation: None })
            .unwrap()
        else {
            panic!()
        };
        claims.into_iter().find(|c| c.id == claim.id).unwrap()
    }
    pub(crate) fn enroll(&self, credential: &DeviceCredential) -> PairedDevice {
        let invitation = self.invite();
        let claim = self.claim(&invitation, credential);
        self.management(Management::Approve(claim.clone())).unwrap();
        let wire::Answer::Enrollment(Some(paired)) = self
            .authenticate(
                credential,
                wire::Action::Finish {
                    claim: claim.id,
                    key: claim.device_public_key,
                },
            )
            .unwrap()
        else {
            panic!()
        };
        paired
    }
    pub(crate) fn serve_next(&self) -> std::thread::JoinHandle<Result<(), CoreError>> {
        self.serve_next_with(service(Refusing))
    }
    pub(crate) fn environment(&self, panes: SharedPaneService) -> crate::host::Environment {
        let (sync, _) = SyncWorker::spawn().unwrap();
        crate::host::Environment::for_tests(panes, sync, Some(Arc::clone(&self.state)))
    }
    pub(crate) fn serve_next_with(
        &self,
        panes: SharedPaneService,
    ) -> std::thread::JoinHandle<Result<(), CoreError>> {
        self.serve_next_in(self.environment(panes))
    }
    /// Serves the next connection on a host that runs Transfers, with Upload Staging below
    /// the fixture's state root.
    pub(crate) fn serve_next_with_transfers(
        &self,
    ) -> std::thread::JoinHandle<Result<(), CoreError>> {
        self.serve_transfers(1)
    }
    /// Serves the next `connections` connections on one host that runs Transfers.
    /// Each must arrive within the accept deadline.
    pub(crate) fn serve_transfers(
        &self,
        connections: usize,
    ) -> std::thread::JoinHandle<Result<(), CoreError>> {
        let transfers = crate::transfer::TransferHost::open(
            &self.paths.uploads(),
            Arc::new(crate::transfer::SystemClock),
            Arc::new(crate::transfer::SystemSpace),
            crate::transfer::Limits::default(),
        )
        .unwrap();
        let serving: Vec<_> = (0..connections)
            .map(|_| {
                let mut environment = self.environment(service(Refusing));
                environment.transfers = Some(Arc::clone(&transfers));
                self.serve_next_in(environment)
            })
            .collect();
        std::thread::spawn(move || {
            let served = serving
                .into_iter()
                .map(|serving| serving.join().unwrap())
                .collect::<Vec<_>>();
            // As a host does once its connections ended.
            transfers.stop();
            served.into_iter().collect()
        })
    }
    fn serve_next_in(
        &self,
        environment: crate::host::Environment,
    ) -> std::thread::JoinHandle<Result<(), CoreError>> {
        let state = Arc::clone(&self.state);
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let accepted = state.lock().unwrap().accept();
                if let Some((stream, generation)) = accepted {
                    let (waker, wake) = Waker::new().unwrap();
                    return host::serve(
                        stream,
                        generation,
                        state,
                        &environment,
                        waker,
                        wake,
                        &host::LaneStop::default(),
                    );
                }
                assert!(Instant::now() < deadline, "QUIC accept deadline");
                std::thread::sleep(Duration::from_millis(2));
            }
        })
    }
    /// An account-local connection, already admitted, and its server thread.
    fn serve_local_with(
        &self,
        panes: SharedPaneService,
    ) -> (CoreLink, std::thread::JoinHandle<()>) {
        let (client, core) = std::os::unix::net::UnixStream::pair().unwrap();
        let environment = self.environment(panes);
        let worker = std::thread::spawn(move || {
            let (waker, wake) = Waker::new().unwrap();
            crate::host::serve_admitted(
                Box::new(UnixCarrier::new(core).unwrap()),
                crate::host::Served {
                    peer: Peer {
                        client: [9; 32],
                        connection: [10; 32],
                        pairing: None,
                    },
                    name: "Local".into(),
                },
                Outbox::new(wake),
                waker,
                &environment,
            )
        });
        let link = spawn_link(
            Box::new(UnixCarrier::new(client).unwrap()),
            Arc::new(|_| {}),
        )
        .unwrap();
        (link, worker)
    }
    pub(crate) fn endpoint(&self) -> String {
        self.invite().endpoint().to_owned()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.state.lock().unwrap().stop();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn network_access_defaults_off_and_retains_only_the_explicit_listener_across_restart() {
    let fixture = Fixture::new();
    let ManagementReply::Status(status) = fixture.management(Management::Status).unwrap() else {
        panic!()
    };
    assert_eq!((status.policy, status.listener), (None, ListenerState::Off));
    assert!(matches!(
        fixture.management(Management::Invite { advertise: None }),
        Err(DirectError::Disabled)
    ));
    fixture.enable();
    let ManagementReply::Status(before) = fixture.management(Management::Status).unwrap() else {
        panic!()
    };
    fixture.state.lock().unwrap().stop();
    let reopened = host::State::open(&fixture.paths).unwrap();
    let (ManagementReply::Status(after), _) = reopened
        .lock()
        .unwrap()
        .manage(None, Management::Status)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(before, after);
    reopened.lock().unwrap().stop();
}

#[test]
fn invitation_links_round_trip_the_endpoint_pin_secret_and_expiry() {
    let fixture = Fixture::new();
    fixture.enable();
    let invitation = fixture.invite();
    let text = invitation.display_text();
    assert!(text.starts_with("spaceterm://pair/"));
    let parsed = Invitation::parse(&text).unwrap();
    assert_eq!(parsed.endpoint(), invitation.endpoint());
    assert_eq!(parsed.machine_pin(), invitation.machine_pin());
    assert_eq!(parsed.machine_name(), invitation.machine_name());
    assert_eq!(parsed.id(), invitation.id());
    assert_eq!(parsed.payload.token, invitation.payload.token);
    assert!(parsed.expires_at_unix_seconds() <= wire::now().unwrap() + 300);

    // Parsing a displayed link must preserve the capability, not mint another one.
    let credential = DeviceCredential::generate().unwrap();
    let claim = fixture.claim(&parsed, &credential);
    fixture.management(Management::Approve(claim)).unwrap();
    let other = DeviceCredential::generate().unwrap();
    assert!(matches!(
        fixture.authenticate(
            &other,
            wire::Action::Claim {
                id: Enrollment::prepare(&invitation, "Second device".into(), &other)
                    .unwrap()
                    .claim_id(),
                token: invitation.payload.token,
                key: crypto::public(other.expose_bytes()).unwrap(),
                name: "Second device".into(),
            }
        ),
        Err(DirectError::AlreadyDecided)
    ));
}

#[test]
fn malformed_links_cannot_change_the_transport_or_remove_the_invitation_secret() {
    let fixture = Fixture::new();
    fixture.enable();
    let invitation = fixture.invite();
    for (field, value) in [
        (
            "endpoint",
            serde_json::json!("ws://127.0.0.1:9231/spaceterm"),
        ),
        ("token", serde_json::json!(vec![0; 32])),
        ("valid_for_seconds", serde_json::json!(0)),
        ("valid_for_seconds", serde_json::json!(301)),
    ] {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let mut payload = serde_json::to_value(&invitation.payload).unwrap();
        payload[field] = value;
        let text = format!(
            "spaceterm://pair/{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap())
        );
        assert!(
            Invitation::parse(&text).is_err(),
            "accepted changed {field}"
        );
    }
    for suffix in ["?redirect=elsewhere", "#secret", "/extra"] {
        assert!(
            Invitation::parse(&format!("{}{suffix}", invitation.display_text().as_str())).is_err()
        );
    }
}

#[test]
fn invalid_device_proof_cannot_consume_an_invitation_or_substitute_an_approval() {
    let fixture = Fixture::new();
    fixture.enable();
    let invitation = fixture.invite();
    let credential = DeviceCredential::generate().unwrap();
    let action = wire::Action::Claim {
        id: Enrollment::prepare(&invitation, "Genuine".into(), &credential)
            .unwrap()
            .claim_id(),
        token: invitation.payload.token,
        key: crypto::public(credential.expose_bytes()).unwrap(),
        name: "Genuine".into(),
    };
    {
        let mut state = fixture.state.lock().unwrap();
        let challenge = state.challenge().unwrap();
        assert!(matches!(
            state.authenticate(
                &challenge,
                &wire::Authentication {
                    action,
                    proof: vec![0; 64]
                }
            ),
            Err(DirectError::AuthenticationRefused)
        ));
    }
    let claim = fixture.claim(&invitation, &credential);
    let mut wrong = claim.clone();
    wrong.device_public_key = [4; 32];
    assert!(matches!(
        fixture.management(Management::Approve(wrong)),
        Err(DirectError::Substituted)
    ));
    let mut wrong = claim.clone();
    wrong.core = [4; 32];
    assert!(matches!(
        fixture.management(Management::Approve(wrong)),
        Err(DirectError::WrongMachine)
    ));
    fixture
        .management(Management::Approve(claim.clone()))
        .unwrap();
    assert!(matches!(
        fixture.management(Management::Approve(claim.clone())),
        Err(DirectError::AlreadyDecided)
    ));
    assert!(matches!(
        fixture.authenticate(
            &credential,
            wire::Action::Claim {
                id: claim.id,
                token: invitation.payload.token,
                key: crypto::public(credential.expose_bytes()).unwrap(),
                name: "Replay".into()
            }
        ),
        Err(DirectError::Substituted)
    ));
}

#[test]
fn an_explicit_owner_rejection_crosses_quic_as_rejected_without_enrolling_the_device() {
    let fixture = Fixture::new();
    fixture.enable();
    let invitation = fixture.invite();
    let credential = DeviceCredential::generate().unwrap();
    let core = fixture.serve_next();
    let mut enrollment =
        Enrollment::claim(&invitation, "Rejected device".into(), &credential).unwrap();
    core.join().unwrap().unwrap();
    let ManagementReply::Claims(claims) = fixture
        .management(Management::Claims { invitation: None })
        .unwrap()
    else {
        panic!()
    };
    let claim = claims
        .into_iter()
        .find(|claim| claim.id == enrollment.claim_id())
        .unwrap();
    let core = fixture.serve_next();
    assert_eq!(enrollment.finish(), Ok(None));
    core.join().unwrap().unwrap();

    fixture.management(Management::Reject(claim.id)).unwrap();
    for _ in 0..2 {
        let core = fixture.serve_next();
        assert_eq!(enrollment.finish(), Err(DirectError::Rejected));
        core.join().unwrap().unwrap();
    }
    assert!(
        matches!(fixture.management(Management::Claims { invitation: None }), Ok(ManagementReply::Claims(claims)) if claims.is_empty())
    );
    assert!(
        matches!(fixture.management(Management::Devices), Ok(ManagementReply::Devices(devices)) if devices.is_empty())
    );
    assert!(matches!(
        fixture.management(Management::Approve(claim)),
        Err(DirectError::AlreadyDecided)
    ));
}

#[test]
fn withdraw_and_signed_cancel_prevent_late_approval_of_the_original_claim() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let invitation = fixture.invite();
    let claim = fixture.claim(&invitation, &credential);
    fixture
        .management(Management::Withdraw(invitation.id()))
        .unwrap();
    assert!(matches!(
        fixture.management(Management::Approve(claim)),
        Err(DirectError::AlreadyDecided)
    ));
    let invitation = fixture.invite();
    let claim = fixture.claim(&invitation, &credential);
    assert!(matches!(
        fixture.authenticate(
            &credential,
            wire::Action::Cancel {
                claim: claim.id,
                key: claim.device_public_key
            }
        ),
        Ok(wire::Answer::Cancelled(None))
    ));
    assert!(matches!(
        fixture.management(Management::Approve(claim)),
        Err(DirectError::AlreadyDecided)
    ));
}

#[test]
fn prepared_enrollment_cancels_before_submission_and_fences_every_late_retry() {
    let fixture = Fixture::new();
    fixture.enable();
    let invitation = fixture.invite();
    let credential = DeviceCredential::generate().unwrap();
    // No accept worker exists: preparation must perform no network operation.
    let mut enrollment =
        Enrollment::prepare(&invitation, "Prepared device".into(), &credential).unwrap();
    let id = enrollment.claim_id();
    assert!(
        matches!(fixture.management(Management::Claims { invitation: None }), Ok(ManagementReply::Claims(claims)) if claims.is_empty())
    );

    // Another signing key cannot cancel this prepared original or consume its invitation.
    let stranger = DeviceCredential::generate().unwrap();
    assert!(matches!(
        fixture.authenticate(
            &stranger,
            wire::Action::Cancel {
                claim: id,
                key: crypto::public(stranger.expose_bytes()).unwrap(),
            }
        ),
        Err(DirectError::Expired)
    ));
    let mut cleanup = Enrollment::resume(
        invitation.endpoint(),
        invitation.machine_pin().clone(),
        id,
        &credential,
    )
    .unwrap();
    assert_eq!(cleanup.submit(), Err(DirectError::InvalidRequest));
    let core = fixture.serve_next();
    assert_eq!(cleanup.cancel(), Ok(None));
    core.join().unwrap().unwrap();
    for _ in 0..2 {
        let core = fixture.serve_next();
        assert_eq!(enrollment.submit(), Err(DirectError::AlreadyDecided));
        core.join().unwrap().unwrap();
        let core = fixture.serve_next();
        assert_eq!(cleanup.cancel(), Ok(None));
        core.join().unwrap().unwrap();
    }
    assert!(
        matches!(fixture.management(Management::Claims { invitation: None }), Ok(ManagementReply::Claims(claims)) if claims.is_empty())
    );
    assert!(
        matches!(fixture.management(Management::Devices), Ok(ManagementReply::Devices(devices)) if devices.is_empty())
    );
}

#[test]
fn both_devices_compare_the_first_authenticated_exchange_across_exact_retries() {
    let fixture = Fixture::new();
    fixture.enable();
    let invitation = fixture.invite();
    let credential = DeviceCredential::generate().unwrap();
    let mut enrollment =
        Enrollment::prepare(&invitation, "Joining device".into(), &credential).unwrap();
    assert_eq!(enrollment.comparison_code(), None);
    let core = fixture.serve_next();
    let code = enrollment.submit().unwrap();
    core.join().unwrap().unwrap();
    let ManagementReply::Claims(claims) = fixture
        .management(Management::Claims { invitation: None })
        .unwrap()
    else {
        panic!()
    };
    let claim = &claims[0];
    assert_eq!(Some(code), enrollment.comparison_code());
    assert_eq!(code, claim.comparison_code());
    assert_eq!(code.to_string().len(), 6);
    assert!(code.to_string().bytes().all(|byte| byte.is_ascii_digit()));

    // A new server nonce on retry must not change what the owner is approving.
    let core = fixture.serve_next();
    assert_eq!(enrollment.submit(), Ok(code));
    core.join().unwrap().unwrap();
    let mut changed = claim.clone();
    changed.exchange_hash[0] ^= 1;
    assert!(matches!(
        fixture.management(Management::Approve(changed)),
        Err(DirectError::Substituted)
    ));
    fixture
        .management(Management::Approve(claim.clone()))
        .unwrap();
    let core = fixture.serve_next();
    assert!(enrollment.finish().unwrap().is_some());
    core.join().unwrap().unwrap();
}

#[test]
fn a_pinned_enrollment_reply_cannot_substitute_the_invitation_identity() {
    let fixture = Fixture::new();
    fixture.enable();
    let invitation = fixture.invite();
    let other = fixture.invite();
    let credential = DeviceCredential::generate().unwrap();
    let mut enrollment =
        Enrollment::prepare(&invitation, "Joining device".into(), &credential).unwrap();
    let state = Arc::clone(&fixture.state);
    let substituted = other.id();
    let core = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let _ = deadline;
        let mut ws = accept_raw(&state);
        let challenge = state.lock().unwrap().challenge().unwrap();
        ws.send(&challenge).unwrap();
        let authentication: wire::Authentication = ws.receive().unwrap();
        let wire::Answer::Claim(mut claim) = state
            .lock()
            .unwrap()
            .authenticate(&challenge, &authentication)
            .unwrap()
        else {
            panic!()
        };
        // Change only the response at the network boundary. The signed claim,
        // exchange hash, device identity and original deadline remain genuine.
        claim.invitation_id = substituted;
        ws.send(&Ok::<_, DirectError>(wire::Answer::Claim(claim)))
            .unwrap();
        let _ = ws.finish(Instant::now() + Duration::from_secs(5));
    });
    assert_eq!(enrollment.submit(), Err(DirectError::Substituted));
    core.join().unwrap();
    assert_eq!(enrollment.comparison_code(), None);
}

#[test]
fn losing_the_first_reply_still_compares_the_original_authenticated_exchange() {
    let fixture = Fixture::new();
    fixture.enable();
    let invitation = fixture.invite();
    let credential = DeviceCredential::generate().unwrap();
    let mut enrollment =
        Enrollment::prepare(&invitation, "Original device".into(), &credential).unwrap();
    let state = Arc::clone(&fixture.state);
    let core = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let _ = deadline;
        let mut ws = accept_raw(&state);
        let challenge = state.lock().unwrap().challenge().unwrap();
        ws.send(&challenge).unwrap();
        let authentication: wire::Authentication = ws.receive().unwrap();
        let wire::Answer::Claim(claim) = state
            .lock()
            .unwrap()
            .authenticate(&challenge, &authentication)
            .unwrap()
        else {
            panic!()
        };
        // Lose only the reply at the network boundary, after real authentication.
        drop(ws);
        claim
    });
    assert_eq!(enrollment.submit(), Err(DirectError::Transport));
    let original = core.join().unwrap();
    assert_eq!(enrollment.comparison_code(), None);
    let core = fixture.serve_next();
    assert_eq!(enrollment.submit(), Ok(original.comparison_code()));
    core.join().unwrap().unwrap();
    fixture.management(Management::Approve(original)).unwrap();
    let core = fixture.serve_next();
    assert!(enrollment.finish().unwrap().is_some());
    core.join().unwrap().unwrap();
}

#[test]
fn a_returned_comparison_must_belong_to_an_exchange_this_enrollment_signed() {
    let fixture = Fixture::new();
    fixture.enable();
    let invitation = fixture.invite();
    let credential = DeviceCredential::generate().unwrap();
    // Another live enrollment with this key claimed first. Its nonce and proofs
    // are not evidence observed by this independently prepared enrollment.
    let original = fixture.claim(&invitation, &credential);
    let mut other = Enrollment::prepare(&invitation, "Test device".into(), &credential).unwrap();
    assert_eq!(other.claim_id(), original.id);
    let core = fixture.serve_next();
    assert_eq!(other.submit(), Err(DirectError::Substituted));
    core.join().unwrap().unwrap();
    assert_eq!(other.comparison_code(), None);
}

#[test]
fn prepared_submission_replays_only_the_same_claim_key_and_name_after_a_lost_reply() {
    let fixture = Fixture::new();
    fixture.enable();
    let invitation = fixture.invite();
    let credential = DeviceCredential::generate().unwrap();
    let mut enrollment =
        Enrollment::prepare(&invitation, "Original device".into(), &credential).unwrap();
    let id = enrollment.claim_id();
    for _ in 0..2 {
        let core = fixture.serve_next();
        enrollment.submit().unwrap();
        core.join().unwrap().unwrap();
    }
    let mut changed =
        Enrollment::prepare(&invitation, "Changed device".into(), &credential).unwrap();
    assert_eq!(changed.claim_id(), id);
    let core = fixture.serve_next();
    assert_eq!(changed.submit(), Err(DirectError::Substituted));
    core.join().unwrap().unwrap();
    let key = crypto::public(credential.expose_bytes()).unwrap();
    assert!(matches!(
        fixture.authenticate(
            &credential,
            wire::Action::Claim {
                id: [99; 32],
                token: invitation.payload.token,
                key,
                name: "Original device".into(),
            }
        ),
        Err(DirectError::Substituted)
    ));
    let ManagementReply::Claims(claims) = fixture
        .management(Management::Claims { invitation: None })
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].id, id);
    fixture
        .management(Management::Approve(claims[0].clone()))
        .unwrap();
    let core = fixture.serve_next();
    let paired = enrollment.finish().unwrap().unwrap();
    core.join().unwrap().unwrap();
    let core = fixture.serve_next();
    let receipt = enrollment.cancel().unwrap().unwrap();
    core.join().unwrap().unwrap();
    assert_eq!(receipt.target, paired.pairing);
}

#[test]
fn prepared_claim_identity_binds_every_machine_pin_field_and_the_signing_key() {
    let fixture = Fixture::new();
    fixture.enable();
    let invitation = fixture.invite();
    let credential = DeviceCredential::generate().unwrap();
    let key = crypto::public(credential.expose_bytes()).unwrap();
    let digest = crypto::hash(&invitation.payload.token);
    let pin = invitation.machine_pin();
    let original = wire::claim_id(pin, invitation.id(), digest, key).unwrap();
    let mut pins = vec![pin.clone(); 4];
    pins[0].build = "spaceterm-preflight".into();
    pins[1].core[0] ^= 1;
    pins[2].public_key[0] ^= 1;
    pins[3].certificate[0] ^= 1;
    for changed in pins {
        assert_ne!(
            wire::claim_id(&changed, invitation.id(), digest, key).unwrap(),
            original
        );
    }
    assert_ne!(
        wire::claim_id(pin, invitation.id(), digest, [99; 32]).unwrap(),
        original
    );
    assert_ne!(
        wire::claim_id(pin, [99; 32], digest, key).unwrap(),
        original
    );
    assert_ne!(
        wire::claim_id(pin, invitation.id(), [99; 32], key).unwrap(),
        original
    );
}

#[test]
fn approved_enrollment_and_cancellation_resolve_the_same_pairing_after_restart() {
    let mut fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let invitation = fixture.invite();
    let claim = fixture.claim(&invitation, &credential);
    let ManagementReply::Approved(info) = fixture
        .management(Management::Approve(claim.clone()))
        .unwrap()
    else {
        panic!()
    };
    fixture.state.lock().unwrap().stop();
    fixture.state = host::State::open(&fixture.paths).unwrap();
    let wire::Answer::Enrollment(Some(paired)) = fixture
        .authenticate(
            &credential,
            wire::Action::Finish {
                claim: claim.id,
                key: claim.device_public_key,
            },
        )
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(paired.pairing, info.pairing);
    let newer = fixture.enroll(&credential);
    let wire::Answer::Cancelled(Some(original)) = fixture
        .authenticate(
            &credential,
            wire::Action::Cancel {
                claim: claim.id,
                key: claim.device_public_key,
            },
        )
        .unwrap()
    else {
        panic!()
    };
    let wire::Answer::Cancelled(Some(repeated)) = fixture
        .authenticate(
            &credential,
            wire::Action::Cancel {
                claim: claim.id,
                key: claim.device_public_key,
            },
        )
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(original, repeated);
    assert!(matches!(
        fixture.authenticate(
            &credential,
            wire::Action::Connect {
                paired: newer.clone()
            }
        ),
        Ok(wire::Answer::Connected)
    ));
    let ManagementReply::Devices(devices) = fixture.management(Management::Devices).unwrap() else {
        panic!()
    };
    assert_eq!(
        devices
            .iter()
            .map(|device| device.pairing)
            .collect::<Vec<_>>(),
        vec![newer.pairing]
    );
    assert!(matches!(
        fixture.authenticate(&credential, wire::Action::Connect { paired }),
        Err(DirectError::Revoked)
    ));
}

#[test]
fn a_revoked_credential_can_repeat_only_its_exact_original_without_affecting_a_new_pairing() {
    let mut fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let old = fixture.enroll(&credential);
    let other = fixture.enroll(&credential);
    let before = std::fs::read(fixture.paths.data.join("direct.json")).unwrap();
    assert!(matches!(
        fixture.authenticate(
            &credential,
            wire::Action::Revoke {
                actor: old.clone(),
                operation: crypto::random().unwrap(),
                target: other.pairing,
            }
        ),
        Err(DirectError::AuthenticationRefused)
    ));
    assert_eq!(
        before,
        std::fs::read(fixture.paths.data.join("direct.json")).unwrap()
    );
    let operation = crypto::random().unwrap();
    let wire::Answer::Revoked(original) = fixture
        .authenticate(
            &credential,
            wire::Action::Revoke {
                actor: old.clone(),
                operation,
                target: old.pairing,
            },
        )
        .unwrap()
    else {
        panic!()
    };
    fixture.state.lock().unwrap().stop();
    fixture.state = host::State::open(&fixture.paths).unwrap();
    let new = fixture.enroll(&credential);
    assert_ne!(old.client, new.client);
    let wire::Answer::Revoked(repeated) = fixture
        .authenticate(
            &credential,
            wire::Action::Revoke {
                actor: old.clone(),
                operation,
                target: old.pairing,
            },
        )
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(original, repeated);
    let before = std::fs::read(fixture.paths.data.join("direct.json")).unwrap();
    for _ in 0..8 {
        assert!(matches!(
            fixture.authenticate(
                &credential,
                wire::Action::Revoke {
                    actor: old.clone(),
                    operation: crypto::random().unwrap(),
                    target: old.pairing
                }
            ),
            Ok(wire::Answer::Revoked(_))
        ));
    }
    assert!(
        before == std::fs::read(fixture.paths.data.join("direct.json")).unwrap(),
        "retired self-confirmation must not allocate ledger entries"
    );
    assert!(matches!(
        fixture.authenticate(
            &credential,
            wire::Action::Revoke {
                actor: old,
                operation,
                target: new.pairing
            }
        ),
        Err(DirectError::AuthenticationRefused)
    ));
    assert!(matches!(
        fixture.authenticate(&credential, wire::Action::Connect { paired: new }),
        Ok(wire::Answer::Connected)
    ));
}

#[test]
fn only_a_fully_admitted_device_updates_its_retained_last_connection_time() {
    fn devices(fixture: &Fixture) -> Vec<DeviceInfo> {
        let ManagementReply::Devices(devices) = fixture.management(Management::Devices).unwrap()
        else {
            panic!()
        };
        devices
    }
    let mut fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let target = fixture.enroll(&credential);
    // Reusing a key on a separate pairing must not share connection metadata.
    let untouched = fixture.enroll(&credential);
    let mut expected = devices(&fixture);
    assert!(
        expected
            .iter()
            .all(|device| device.last_connected_at_unix_seconds.is_none())
    );
    let endpoint = fixture.endpoint();
    let wrong_key = DeviceCredential::generate().unwrap();
    let core = fixture.serve_next();
    assert!(matches!(
        DirectConnection::connect(&endpoint, &target, &wrong_key),
        Err(DirectError::AuthenticationRefused)
    ));
    core.join().unwrap().unwrap();

    let core = fixture.serve_next();
    let connection = DirectConnection::connect(&endpoint, &target, &credential).unwrap();
    assert!(admitted(connection, &untouched.client, "Spoofed", &target).is_err());
    assert_eq!(core.join().unwrap(), Err(CoreError::AuthenticationRefused));
    assert_eq!(devices(&fixture), expected);

    let before = wire::now().unwrap();
    let core = fixture.serve_next();
    let connection = connect(&endpoint, &target, &credential);
    let Ok(ManagementReply::Devices(observed)) = manage(&connection, Management::Devices) else {
        panic!()
    };
    let timestamp = observed
        .iter()
        .find(|device| device.pairing == target.pairing)
        .unwrap()
        .last_connected_at_unix_seconds
        .unwrap();
    assert!((before..=wire::now().unwrap()).contains(&timestamp));
    expected
        .iter_mut()
        .find(|device| device.pairing == target.pairing)
        .unwrap()
        .last_connected_at_unix_seconds = Some(timestamp);
    assert_eq!(observed, expected);
    drop(connection);
    let _ = core.join().unwrap();
    fixture.state.lock().unwrap().stop();
    fixture.state = host::State::open(&fixture.paths).unwrap();
    assert_eq!(devices(&fixture), expected);
}

#[test]
fn a_paired_device_reaches_the_service_lane_as_its_own_pairing() {
    use crate::protocol::Preamble;
    use crate::service::lane::{LaneReply, LaneRequest, MAX_FRAME};
    use crate::service::operations::{Action, Actor, Ledger, OperationId, Record, State};
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);
    let endpoint = fixture.endpoint();
    let lane = crate::service::lane::tests::serving(&fixture.paths);
    // One outcome of this pairing and one of another, as earlier operations left them.
    let mut ledger =
        Ledger::in_directory(crate::storage::Directory::open(&fixture.paths.data, false).unwrap());
    for (id, pairing) in [(1, paired.pairing), (2, [3; 32])] {
        let operation = OperationId([id; 16]);
        ledger
            .admit(Record {
                id: operation,
                actor: Actor {
                    pairing: Some(pairing),
                    client: paired.client,
                },
                core: paired.pin.core,
                boot: [0; 32],
                action: Action::Stop,
                observation_digest: [0; 32],
                candidate: None,
                state: State::Admitted,
                updated_at: 0,
                orphaned: false,
            })
            .unwrap();
        ledger.mark(&operation, State::Done).unwrap();
    }
    let state = Arc::clone(&fixture.state);
    let mut environment = fixture.environment(service(Refusing));
    environment.lane = Some(lane);
    let core = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let accepted = state.lock().unwrap().accept();
            if let Some((stream, generation)) = accepted {
                let (waker, wake) = Waker::new().unwrap();
                return host::serve(
                    stream,
                    generation,
                    state,
                    &environment,
                    waker,
                    wake,
                    &host::LaneStop::default(),
                );
            }
            assert!(Instant::now() < deadline, "QUIC accept deadline");
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    let connection = DirectConnection::connect(&endpoint, &paired, &credential).unwrap();
    let name: ClientName = "Laptop CLI".into();
    let mut stream = connection
        .admit_service_lane(crate::protocol::Caller {
            client: &paired.client,
            name: &name,
            agent: None,
        })
        .unwrap()
        .0;
    let mut call = |request: LaneRequest| {
        let deadline = Instant::now() + Duration::from_secs(5);
        Preamble::send(
            stream.as_mut(),
            &serde_json::to_vec(&request).unwrap(),
            deadline,
        )
        .unwrap();
        serde_json::from_slice::<LaneReply>(
            &Preamble::receive(stream.as_mut(), MAX_FRAME, deadline).unwrap(),
        )
        .unwrap()
    };
    // A full-size upload chunk is larger than the admission window, and still arrives.
    let chunk = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        vec![7u8; crate::service::lane::MAX_CHUNK],
    );
    assert_eq!(
        call(LaneRequest::UploadChunk {
            upload: "none".into(),
            offset: 0,
            data: chunk,
        }),
        LaneReply::Error {
            code: "changed".into()
        }
    );
    let own = OperationId([1; 16]).to_string();
    assert!(matches!(
        call(LaneRequest::Resolve {
            operation: own.clone()
        }),
        LaneReply::Receipt(_)
    ));
    assert_eq!(
        call(LaneRequest::Acknowledge { operation: own }),
        LaneReply::Acknowledged
    );
    assert_eq!(
        call(LaneRequest::Acknowledge {
            operation: OperationId([2; 16]).to_string()
        }),
        LaneReply::Error {
            code: "authentication_refused".into()
        }
    );
    drop(stream);
    assert_eq!(core.join().unwrap(), Ok(()));
}

#[test]
fn quic_validates_the_actual_pin_and_refuses_a_spoofed_terminal_client_identity() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);
    let endpoint = fixture.endpoint();
    let core = fixture.serve_next();
    let mut wrong = paired.clone();
    wrong.pin.certificate[0] ^= 1;
    assert!(matches!(
        DirectConnection::connect(&endpoint, &wrong, &credential),
        Err(DirectError::PinMismatch)
    ));
    assert!(core.join().unwrap().is_err());
    let core = fixture.serve_next();
    let connection = DirectConnection::connect(&endpoint, &paired, &credential).unwrap();
    assert!(admitted(connection, &[9; 32], "Spoofed", &paired).is_err());
    assert_eq!(core.join().unwrap(), Err(CoreError::AuthenticationRefused));
    let core = fixture.serve_next();
    let connection = connect(&endpoint, &paired, &credential);
    assert!(matches!(
        manage(&connection, Management::Status),
        Ok(ManagementReply::Status(_))
    ));
    for _ in 0..20 {
        assert!(matches!(
            request(
                &connection,
                Operation::ReleaseAttachment {
                    attachment: crate::attachments::Attachment {
                        workspace: [1; 32],
                        generation: 1
                    },
                }
            ),
            Err(RequestError::Refused(Refusal::Unsupported))
        ));
    }
    drop(connection);
    let _ = core.join().unwrap();
}

#[test]
fn an_unadmitted_peer_cannot_send_a_message_larger_than_the_authentication_bound() {
    let fixture = Fixture::new();
    let (listener, endpoint) = listener(&fixture.state);
    let pin = fixture.state.lock().unwrap().pin.clone();
    let challenge = fixture.state.lock().unwrap().challenge();
    let core = std::thread::spawn(move || {
        let mut stream = accept_from(&listener);
        // The client accepts L0 once the server first writes on it.
        let _ = stream.send(&challenge.ok());
        stream.receive::<serde_json::Value>()
    });
    let credential = DeviceCredential::generate().unwrap();
    let mut stream = quic::dial_until(&endpoint, &pin, &credential, None).unwrap();
    let oversized = (wire::MAX_AUTH_FRAME as u32 + 1).to_be_bytes();
    let deadline = Instant::now() + Duration::from_secs(5);
    stream.send_bytes(&oversized, deadline).unwrap();
    // The server refuses on the length alone and may close before the body leaves.
    let _ = stream.send_bytes(&vec![b'1'; wire::MAX_AUTH_FRAME + 1], deadline);
    assert_eq!(core.join().unwrap().err(), Some(DirectError::Transport));
}

#[test]
fn the_quic_carrier_moves_frames_larger_than_its_buffers_in_order() {
    use crate::connection::carrier::{Carrier, Offer, Priority};
    let fixture = Fixture::new();
    let (listener, endpoint) = listener(&fixture.state);
    let pin = fixture.state.lock().unwrap().pin.clone();
    // Whole frames of the largest size.
    let frames: Vec<Vec<u8>> = (0..3u8)
        .map(|index| {
            let mut frame = vec![0; crate::protocol::limits::MAX_FRAME_BYTES];
            let len = (frame.len() - 4) as u32;
            frame[..4].copy_from_slice(&len.to_be_bytes());
            frame[4] = crate::protocol::Kind::Frame as u8;
            frame[5..].fill(index);
            frame
        })
        .collect();
    let expected = frames.clone();
    let core = std::thread::spawn(move || {
        let mut stream = accept_from(&listener);
        stream.send(&"open").unwrap();
        let mut carrier = stream.into_carrier();
        let mut queue = frames.into_iter();
        let mut held = queue.next();
        let deadline = Instant::now() + Duration::from_secs(10);
        while held.is_some() || carrier.flush().unwrap().pending {
            if let Some(frame) = &held
                && carrier.offer(frame, Priority::L1).unwrap() == Offer::Accepted
            {
                held = queue.next();
                continue;
            }
            carrier.flush().unwrap();
            let readiness = carrier.readiness();
            let until = readiness.deadline.map_or(deadline, |at| at.min(deadline));
            crate::connection::io::wait_fd(readiness.read, false, until);
            let _ = carrier.receive();
            assert!(Instant::now() < deadline);
        }
        carrier.close();
        while carrier.flush().unwrap().pending && Instant::now() < deadline {
            let readiness = carrier.readiness();
            let until = readiness.deadline.map_or(deadline, |at| at.min(deadline));
            crate::connection::io::wait_fd(readiness.read, false, until);
        }
    });
    let credential = DeviceCredential::generate().unwrap();
    let mut stream = quic::dial_until(&endpoint, &pin, &credential, None).unwrap();
    assert_eq!(stream.receive::<String>().unwrap(), "open");
    let mut carrier = stream.into_carrier();
    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while received.len() < expected.len() {
        match carrier.receive().unwrap() {
            Some(frame) => {
                let mut bytes = ((frame.body.len() + 1) as u32).to_be_bytes().to_vec();
                bytes.push(frame.kind);
                bytes.extend_from_slice(&frame.body);
                received.push(bytes);
            }
            None => {
                carrier.flush().unwrap();
                let readiness = carrier.readiness();
                let until = readiness.deadline.map_or(deadline, |at| at.min(deadline));
                crate::connection::io::wait_fd(readiness.read, false, until);
                assert!(Instant::now() < deadline);
            }
        }
    }
    assert!(received == expected);
    core.join().unwrap();
}

#[test]
fn a_valid_tls_pin_does_not_replace_validation_of_the_machines_public_claim_proof() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);
    let (listener, endpoint) = listener(&fixture.state);
    let mut challenge = fixture.state.lock().unwrap().challenge().unwrap();
    challenge.proof[0] ^= 1;
    let core = std::thread::spawn(move || {
        let mut stream = accept_from(&listener);
        stream.send(&challenge).unwrap();
        assert!(
            stream.receive::<wire::Authentication>().is_err(),
            "the client must refuse before supplying a device proof"
        );
    });
    assert!(matches!(
        DirectConnection::connect(&endpoint, &paired, &credential),
        Err(DirectError::AuthenticationRefused)
    ));
    core.join().unwrap();
}

#[test]
fn a_retired_network_access_generation_refuses_inflight_proof_and_late_registration_after_reenable()
{
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);
    let challenge = fixture.state.lock().unwrap().challenge().unwrap();
    let outbox = Outbox::new(Arc::new(|| {}));
    fixture
        .state
        .lock()
        .unwrap()
        .register(
            &paired,
            challenge.generation,
            [5; 32],
            paired.client,
            None,
            Some(outbox.clone()),
            Box::new(Quiet),
        )
        .unwrap();
    let action = wire::Action::Connect {
        paired: paired.clone(),
    };
    let proof = crypto::sign(
        credential.expose_bytes(),
        &wire::transcript("device", &paired.pin, &challenge.nonce, &action).unwrap(),
    )
    .unwrap();
    let ManagementReply::Status(status) = fixture.management(Management::Status).unwrap() else {
        panic!()
    };
    fixture
        .management(Management::SetPolicy {
            enabled: false,
            policy: None,
        })
        .unwrap();
    fixture
        .management(Management::SetPolicy {
            enabled: true,
            policy: status.policy,
        })
        .unwrap();
    let mut state = fixture.state.lock().unwrap();
    assert!(
        outbox.is_closing(),
        "a request already read from the retired peer is never dispatched under the replacement policy"
    );
    assert!(matches!(
        state.authenticate(&challenge, &wire::Authentication { action, proof }),
        Err(DirectError::Disabled)
    ));
    assert_eq!(
        state.register(
            &paired,
            challenge.generation,
            [6; 32],
            paired.client,
            None,
            Some(Outbox::new(Arc::new(|| {}))),
            Box::new(Quiet)
        ),
        Err(DirectError::Disabled)
    );
    assert_eq!(
        state.authorized(&paired),
        Ok(()),
        "the pairing remains valid under new explicit Network Access"
    );
}

#[test]
fn a_connection_accepted_before_policy_replacement_cannot_join_the_new_listener() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);
    let endpoint = fixture.endpoint();
    let client =
        std::thread::spawn(move || DirectConnection::connect(&endpoint, &paired, &credential));
    let deadline = Instant::now() + Duration::from_secs(5);
    let (stream, generation) = loop {
        if let Some(accepted) = fixture.state.lock().unwrap().accept() {
            break accepted;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    };
    let ManagementReply::Status(status) = fixture.management(Management::Status).unwrap() else {
        panic!()
    };
    fixture
        .management(Management::SetPolicy {
            enabled: false,
            policy: None,
        })
        .unwrap();
    fixture
        .management(Management::SetPolicy {
            enabled: true,
            policy: status.policy,
        })
        .unwrap();
    let environment = fixture.environment(service(Refusing));
    let (waker, wake) = Waker::new().unwrap();
    assert_eq!(
        host::serve(
            stream,
            generation,
            Arc::clone(&fixture.state),
            &environment,
            waker,
            wake,
            &host::LaneStop::default(),
        ),
        Err(CoreError::Direct(DirectError::Disabled))
    );
    assert!(client.join().unwrap().is_err());
}

#[test]
fn revocation_closes_every_authorized_connection_and_notifies_only_the_target_runtime_identity() {
    struct Runtime(Arc<Mutex<Vec<[u8; 32]>>>);
    impl PaneService for Runtime {
        fn admitted(&mut self, _: &Peer, _: ClientName, _: Outbox) {}
        fn request(&mut self, _: &Peer, _: RequestId, _: Operation) -> Dispatch {
            Dispatch::reply(Ok(ReplyBody::Done))
        }
        fn input(&mut self, _: &Peer, _: Input) {}
        fn view(&mut self, _: &Peer, _: View) {}
        fn effect_done(&mut self, _: &Peer, _: EffectDone) {}
        fn acknowledge(&mut self, _: &Peer, _: u64) {}
        fn revoked(&mut self, client: [u8; 32]) {
            self.0.lock().unwrap().push(client);
        }
        fn disconnected(&mut self, _: &Peer) {}
        fn shutdown(&mut self) -> Result<(), CoreError> {
            Ok(())
        }
    }
    let fixture = Fixture::new();
    fixture.enable();
    let target_key = DeviceCredential::generate().unwrap();
    let target = fixture.enroll(&target_key);
    let actor_key = DeviceCredential::generate().unwrap();
    let actor = fixture.enroll(&actor_key);
    let endpoint = fixture.endpoint();
    let retired = Arc::new(Mutex::new(Vec::new()));
    let runtime = service(Runtime(Arc::clone(&retired)));
    let one = fixture.serve_next_with(Arc::clone(&runtime));
    let first = connect(&endpoint, &target, &target_key);
    let two = fixture.serve_next_with(Arc::clone(&runtime));
    let second = connect(&endpoint, &target, &target_key);
    let three = fixture.serve_next_with(Arc::clone(&runtime));
    let other = connect(&endpoint, &actor, &actor_key);
    // An agent of the target pairing is retired with it.
    let agent: crate::protocol::AgentName = "agent-1".parse().unwrap();
    let four = fixture.serve_next_with(Arc::clone(&runtime));
    let agent_link = {
        let connection = DirectConnection::connect(&endpoint, &target, &target_key).unwrap();
        let carrier = connection
            .admit(crate::protocol::Caller {
                client: &target.client,
                name: &"Test CLI agent-1".into(),
                agent: Some(&agent),
            })
            .unwrap()
            .0;
        spawn_link(carrier, Arc::new(|_| {})).unwrap()
    };
    assert!(matches!(
        manage(
            &other,
            Management::Revoke {
                operation: crypto::random().unwrap(),
                target: target.pairing,
            }
        ),
        Err(DirectError::AuthenticationRefused)
    ));
    assert!(matches!(
        manage(&other, Management::Status),
        Ok(ManagementReply::Status(_))
    ));
    assert!(retired.lock().unwrap().is_empty());
    let (local, local_worker) = fixture.serve_local_with(Arc::clone(&runtime));
    assert!(matches!(
        manage(
            &local,
            Management::Revoke {
                operation: crypto::random().unwrap(),
                target: target.pairing,
            }
        ),
        Ok(ManagementReply::Revoked(_))
    ));
    drop(local);
    local_worker.join().unwrap();
    assert_eq!(
        *retired.lock().unwrap(),
        vec![target.client, agent.client(&target.client)]
    );
    // The live connections of the revoked pairing end at once with a typed goodbye.
    for link in [&first, &second, &agent_link] {
        assert_eq!(
            ended(link),
            LinkError::Goodbye(crate::protocol::Fatal::Revoked)
        );
    }
    assert_eq!(other.health(), crate::connection::link::Health::Live);
    fixture
        .management(Management::SetPolicy {
            enabled: false,
            policy: None,
        })
        .unwrap();
    assert_eq!(
        ended(&other),
        LinkError::Goodbye(crate::protocol::Fatal::Revoked)
    );
    drop((first, second, other, agent_link));
    for core in [one, two, three, four] {
        let _ = core.join().unwrap();
    }
    let core = fixture.serve_next();
    // Re-enable only by explicit account authority; revoked credentials still cannot join.
    fixture.enable();
    let endpoint = fixture.endpoint();
    assert!(matches!(
        DirectConnection::connect(&endpoint, &target, &target_key),
        Err(DirectError::Revoked)
    ));
    let _ = core.join().unwrap();
}

#[test]
fn a_paired_protocol_connection_cannot_write_native_stop_policy() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);
    let core = fixture.serve_next();
    let connection = connect(&fixture.endpoint(), &paired, &credential);
    assert!(matches!(
        request(&connection, Operation::Shutdown),
        Err(RequestError::Refused(Refusal::Unsupported))
    ));
    assert!(!fixture.paths.data.join("service.json").exists());
    assert!(matches!(
        manage(&connection, Management::Status),
        Ok(ManagementReply::Status(_))
    ));
    drop(connection);
    let _ = core.join().unwrap();
}

fn setup(
    fixture: &Fixture,
    mut operation: OperationId,
    credential: &DeviceCredential,
) -> Management {
    let ManagementReply::Status(status) = fixture.management(Management::Status).unwrap() else {
        panic!()
    };
    let policy = status.policy.clone().unwrap_or_else(|| {
        host::tests::reserve_policy(&fixture.state, std::net::Ipv4Addr::LOCALHOST.into())
    });
    operation[..8].copy_from_slice(&status.setup_generation.to_be_bytes());
    Management::Setup {
        generation: status.setup_generation,
        pin: status.pin,
        expected_policy: status.policy,
        expected_enabled: status.enabled,
        endpoint: format!("quic://{}", policy.bind),
        policy,
        operation,
        public_key: credential.public_key().unwrap(),
        name: "Setup device".into(),
    }
}
fn reserve(fixture: &Fixture, request: &Management) {
    let Management::Setup {
        generation,
        pin,
        expected_policy,
        expected_enabled,
        endpoint,
        policy,
        operation,
        public_key,
        name,
    } = request.clone()
    else {
        panic!()
    };
    assert!(matches!(
        fixture.management(Management::PrepareSetup {
            generation,
            pin,
            expected_policy,
            expected_enabled,
            endpoint,
            policy,
            operation,
            public_key,
            name
        }),
        Ok(ManagementReply::SetupPrepared)
    ));
}

fn direct_status(fixture: &Fixture) -> DirectStatus {
    let ManagementReply::Status(status) = fixture.management(Management::Status).unwrap() else {
        panic!()
    };
    status
}

#[test]
fn setup_reports_port_in_use_when_the_saved_listener_cannot_bind_after_restart() {
    let mut fixture = Fixture::new();
    let address = fixture.listen_at(std::net::Ipv4Addr::LOCALHOST.into());
    fixture.state.lock().unwrap().stop();
    let holder = UdpSocket::bind(address).unwrap();
    fixture.state = host::State::open(&fixture.paths).unwrap();
    assert!(matches!(
        direct_status(&fixture).listener,
        ListenerState::Starting { .. }
    ));
    let credential = DeviceCredential::generate().unwrap();
    let request = setup(&fixture, [6; 32], &credential);
    reserve(&fixture, &request);

    assert!(matches!(
        fixture.management(request.clone()),
        Err(DirectError::PortInUse)
    ));
    assert!(matches!(
        fixture.management(Management::Devices),
        Ok(ManagementReply::Devices(devices)) if devices.is_empty()
    ));
    drop(holder);
    assert!(matches!(
        fixture.management(request),
        Ok(ManagementReply::Setup(_))
    ));
}

/// Sets up a device that turns Network Access on at a new loopback listener, as Add Machine does
/// on a computer whose Network Access is off or elsewhere. Returns the setup's pin and
/// operation, and how to put Network Access back as it was.
fn set_up_elsewhere(
    fixture: &Fixture,
    operation: OperationId,
) -> (MachinePin, OperationId, NetworkRestore) {
    let before = direct_status(fixture);
    let installed =
        host::tests::reserve_policy(&fixture.state, std::net::Ipv4Addr::LOCALHOST.into());
    let mut operation = operation;
    operation[..8].copy_from_slice(&before.setup_generation.to_be_bytes());
    let request = Management::Setup {
        generation: before.setup_generation,
        pin: before.pin.clone(),
        expected_policy: before.policy.clone(),
        expected_enabled: before.enabled,
        endpoint: format!("quic://{}", installed.bind),
        policy: installed.clone(),
        operation,
        public_key: DeviceCredential::generate().unwrap().public_key().unwrap(),
        name: "Setup device".into(),
    };
    reserve(fixture, &request);
    assert!(matches!(
        fixture.management(request),
        Ok(ManagementReply::Setup(_))
    ));
    let after = direct_status(fixture);
    assert_eq!(
        (after.policy, after.enabled),
        (Some(installed.clone()), true)
    );
    (
        before.pin.clone(),
        operation,
        NetworkRestore::new(installed, &before),
    )
}

fn cancel_and_restore(
    fixture: &Fixture,
    pin: &MachinePin,
    operation: OperationId,
    restore: &NetworkRestore,
) -> Option<RestoredAccess> {
    let Ok(ManagementReply::SetupCancelled { restored, .. }) =
        fixture.management(Management::CancelSetup {
            pin: pin.clone(),
            operation,
            restore: Some(restore.clone()),
        })
    else {
        panic!("the cancellation was refused")
    };
    restored
}

/// A cancellation that restores Network Access turns it back off when setup turned it on, and a
/// repeated cancellation, as after a lost reply, agrees.
#[test]
fn a_setup_cancellation_puts_network_access_back_off() {
    let fixture = Fixture::new();
    let (pin, operation, restore) = set_up_elsewhere(&fixture, [96; 32]);
    for _ in 0..2 {
        assert_eq!(
            cancel_and_restore(&fixture, &pin, operation, &restore),
            Some(RestoredAccess::Off)
        );
        assert!(!direct_status(&fixture).enabled);
    }
}

/// Network Access that someone changed while setup waited stays as they set it, and the
/// cancellation says it kept that choice. The setup's pairing is revoked all the same.
#[test]
fn a_setup_cancellation_keeps_network_access_changed_meanwhile() {
    let fixture = Fixture::new();
    let (pin, operation, restore) = set_up_elsewhere(&fixture, [97; 32]);
    let newer = host::tests::reserve_policy(&fixture.state, std::net::Ipv4Addr::LOCALHOST.into());
    fixture
        .management(Management::SetPolicy {
            policy: Some(newer.clone()),
            enabled: true,
        })
        .unwrap();
    assert_eq!(
        cancel_and_restore(&fixture, &pin, operation, &restore),
        Some(RestoredAccess::Kept)
    );
    let status = direct_status(&fixture);
    assert_eq!((status.policy, status.enabled), (Some(newer), true));
    assert!(matches!(
        fixture.management(Management::Devices),
        Ok(ManagementReply::Devices(devices)) if devices.is_empty()
    ));
}

/// A restore SpaceTerm Core can't apply says so, and Network Access stays on as setup turned it
/// on. Here another app took the earlier address's port while setup waited.
#[test]
fn a_setup_cancellation_that_cannot_restore_says_it_failed() {
    let fixture = Fixture::new();
    let earlier = fixture.listen_at(std::net::Ipv4Addr::LOCALHOST.into());
    let (pin, operation, restore) = set_up_elsewhere(&fixture, [98; 32]);
    let deadline = Instant::now() + Duration::from_secs(10);
    let _taken = loop {
        match UdpSocket::bind(earlier) {
            Ok(socket) => break socket,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => panic!("the earlier port stayed held: {error}"),
        }
    };
    assert_eq!(
        cancel_and_restore(&fixture, &pin, operation, &restore),
        Some(RestoredAccess::Failed)
    );
    let status = direct_status(&fixture);
    assert_eq!(
        (status.policy, status.enabled),
        (Some(restore.installed.clone()), true)
    );
}

/// Another setup that began and then stopped while this one waited leaves nothing that relies
/// on Network Access, so this setup still turns it back off.
#[test]
fn a_setup_cancellation_restores_after_another_setup_began_and_stopped() {
    let fixture = Fixture::new();
    let (pin, operation, restore) = set_up_elsewhere(&fixture, [99; 32]);
    let other = setup(&fixture, [100; 32], &DeviceCredential::generate().unwrap());
    reserve(&fixture, &other);
    let Management::Setup {
        operation: other, ..
    } = other
    else {
        panic!()
    };
    assert!(matches!(
        fixture.management(Management::CancelSetup {
            pin: pin.clone(),
            operation: other,
            restore: None,
        }),
        Ok(ManagementReply::SetupCancelled { .. })
    ));
    assert_eq!(
        cancel_and_restore(&fixture, &pin, operation, &restore),
        Some(RestoredAccess::Off)
    );
    assert!(!direct_status(&fixture).enabled);
}

/// Another setup still pending over the Network Access this setup turned on relies on it, so
/// it stays on, and the cancellation says another device uses it.
#[test]
fn a_setup_cancellation_leaves_network_access_another_setup_relies_on() {
    let fixture = Fixture::new();
    let (pin, operation, restore) = set_up_elsewhere(&fixture, [101; 32]);
    let other = setup(&fixture, [102; 32], &DeviceCredential::generate().unwrap());
    reserve(&fixture, &other);
    assert_eq!(
        cancel_and_restore(&fixture, &pin, operation, &restore),
        Some(RestoredAccess::InUse)
    );
    let status = direct_status(&fixture);
    assert_eq!(
        (status.policy, status.enabled),
        (Some(restore.installed.clone()), true)
    );
}

#[test]
fn prepared_setup_can_be_cancelled_over_quic_before_admission_and_after_restart() {
    let fixture = Fixture::new();
    fixture.enable();
    let endpoint = fixture.endpoint();
    let credential = DeviceCredential::generate().unwrap();
    let request = setup(&fixture, [90; 32], &credential);
    reserve(&fixture, &request);
    let Management::Setup { pin, operation, .. } = &request else {
        panic!()
    };
    let mut cleanup = Enrollment::resume(&endpoint, pin.clone(), *operation, &credential).unwrap();
    let worker = fixture.serve_next();
    assert_eq!(cleanup.cancel().unwrap(), None);
    worker.join().unwrap().unwrap();
    fixture.state.lock().unwrap().stop();
    let reopened = host::State::open(&fixture.paths).unwrap();
    let result = reopened.lock().unwrap().manage(None, request);
    assert!(matches!(result, Err(DirectError::AlreadyDecided)));
    assert!(
        matches!(reopened.lock().unwrap().manage(None, Management::Devices), Ok((ManagementReply::Devices(devices), _)) if devices.is_empty())
    );
    reopened.lock().unwrap().stop();
}

#[test]
fn account_setup_cancellation_checks_the_original_pin_and_fences_admission_with_network_off() {
    let fixture = Fixture::new();
    let credential = DeviceCredential::generate().unwrap();
    let operation = [95; 32];
    let request = setup(&fixture, operation, &credential);
    reserve(&fixture, &request);
    let Management::Setup { pin, operation, .. } = &request else {
        panic!()
    };
    let operation = *operation;
    let mut changed = pin.clone();
    changed.certificate[0] ^= 1;
    assert!(matches!(
        fixture.management(Management::CancelSetup {
            pin: changed,
            operation,
            restore: None,
        }),
        Err(DirectError::PinMismatch)
    ));
    // A refusal cannot retire or alter the original prepared operation.
    reserve(&fixture, &request);
    for _ in 0..2 {
        assert!(matches!(
            fixture.management(Management::CancelSetup {
                pin: pin.clone(),
                operation,
                restore: None,
            }),
            Ok(ManagementReply::SetupCancelled {
                pin: confirmed,
                operation: confirmed_operation,
                restored: None,
            }) if confirmed == *pin && confirmed_operation == operation
        ));
    }
    fixture.state.lock().unwrap().stop();
    let reopened = host::State::open(&fixture.paths).unwrap();
    assert!(matches!(
        reopened.lock().unwrap().manage(None, request),
        Err(DirectError::AlreadyDecided)
    ));
    assert!(matches!(
        reopened.lock().unwrap().manage(None, Management::Status),
        Ok((ManagementReply::Status(status), _))
            if !status.enabled && status.listener == ListenerState::Off
    ));
    reopened.lock().unwrap().stop();
}

#[test]
fn setup_retries_recover_one_pairing_after_lost_reply_and_reject_substituted_originals() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let request = setup(&fixture, [91; 32], &credential);
    assert!(matches!(
        fixture.management(request.clone()),
        Err(DirectError::InvalidRequest)
    ));
    reserve(&fixture, &request);
    let ManagementReply::Setup(paired) = fixture.management(request.clone()).unwrap() else {
        panic!()
    };
    fixture.state.lock().unwrap().stop();
    let reopened = host::State::open(&fixture.paths).unwrap();
    let (ManagementReply::Setup(retried), _) = reopened
        .lock()
        .unwrap()
        .manage(None, request.clone())
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(retried, paired);
    assert!(
        matches!(reopened.lock().unwrap().manage(None, Management::Devices), Ok((ManagementReply::Devices(devices), _)) if devices.len() == 1)
    );
    for changed_field in 0..7 {
        let mut changed = request.clone();
        let Management::Setup {
            pin,
            expected_policy,
            expected_enabled,
            endpoint,
            policy,
            public_key,
            name,
            ..
        } = &mut changed
        else {
            panic!()
        };
        match changed_field {
            0 => pin.core[0] ^= 1,
            1 => policy
                .bind
                .set_port(if policy.bind.port() == 1 { 2 } else { 1 }),
            2 => public_key[0] ^= 1,
            3 => *name = "Another client".into(),
            4 => *expected_policy = None,
            5 => *expected_enabled = !*expected_enabled,
            _ => *endpoint = format!("quic://another.example:{}", policy.bind.port()),
        }
        assert!(matches!(
            reopened.lock().unwrap().manage(None, changed),
            Err(DirectError::PinMismatch | DirectError::Substituted)
        ));
    }
    reopened.lock().unwrap().stop();
}

#[test]
fn setup_requires_the_observed_policy_before_preparation_and_enrollment() {
    let fixture = Fixture::new();
    let credential = DeviceCredential::generate().unwrap();
    let stale = setup(&fixture, [96; 32], &credential);
    fixture.enable();
    let Management::Setup {
        generation,
        pin,
        expected_policy,
        expected_enabled,
        endpoint,
        policy,
        operation,
        public_key,
        name,
    } = stale
    else {
        panic!()
    };
    assert!(matches!(
        fixture.management(Management::PrepareSetup {
            generation,
            pin,
            expected_policy,
            expected_enabled,
            endpoint,
            policy,
            operation,
            public_key,
            name,
        }),
        Err(DirectError::PolicyChanged)
    ));

    let request = setup(&fixture, [97; 32], &credential);
    reserve(&fixture, &request);
    fixture
        .management(Management::SetPolicy {
            enabled: false,
            policy: None,
        })
        .unwrap();
    fixture.state.lock().unwrap().stop();
    let reopened = host::State::open(&fixture.paths).unwrap();
    assert!(matches!(
        reopened.lock().unwrap().manage(None, request),
        Err(DirectError::PolicyChanged)
    ));
    assert!(matches!(
        reopened.lock().unwrap().manage(None, Management::Devices),
        Ok((ManagementReply::Devices(devices), _)) if devices.is_empty()
    ));
    assert!(matches!(
        reopened.lock().unwrap().manage(None, Management::Status),
        Ok((ManagementReply::Status(status), _)) if !status.enabled
    ));
    reopened.lock().unwrap().stop();
}

#[test]
fn admitted_setup_retry_returns_its_original_pairing_without_replacing_a_changed_policy() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let request = setup(&fixture, [98; 32], &credential);
    reserve(&fixture, &request);
    let ManagementReply::Setup(original) = fixture.management(request.clone()).unwrap() else {
        panic!()
    };
    fixture
        .management(Management::SetPolicy {
            enabled: false,
            policy: None,
        })
        .unwrap();
    reserve(&fixture, &request);
    assert!(matches!(
        fixture.management(request),
        Ok(ManagementReply::Setup(paired)) if paired == original
    ));
    assert!(matches!(
        fixture.management(Management::Status),
        Ok(ManagementReply::Status(status)) if !status.enabled
    ));
}

#[test]
fn lost_setup_reply_uses_the_original_claim_for_key_bound_quic_cleanup() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let operation = [92; 32];
    let request = setup(&fixture, operation, &credential);
    let Management::Setup { operation, .. } = &request else {
        panic!()
    };
    let operation = *operation;
    reserve(&fixture, &request);
    let ManagementReply::Setup(paired) = fixture.management(request.clone()).unwrap() else {
        panic!()
    };
    let mut cleanup = Enrollment::resume(
        &fixture.endpoint(),
        paired.pin.clone(),
        operation,
        &credential,
    )
    .unwrap();
    let wrong = DeviceCredential::generate().unwrap();
    let mut wrong_cleanup =
        Enrollment::resume(&fixture.endpoint(), paired.pin.clone(), operation, &wrong).unwrap();
    let worker = fixture.serve_next();
    assert_eq!(wrong_cleanup.cancel(), Err(DirectError::Substituted));
    worker.join().unwrap().unwrap();
    for _ in 0..2 {
        let worker = fixture.serve_next();
        assert_eq!(cleanup.cancel().unwrap().unwrap().target, paired.pairing);
        worker.join().unwrap().unwrap();
    }
    assert!(matches!(
        fixture.management(request),
        Err(DirectError::Revoked)
    ));
    let next = setup(&fixture, [93; 32], &credential);
    reserve(&fixture, &next);
    let ManagementReply::Setup(later) = fixture.management(next).unwrap() else {
        panic!()
    };
    assert_ne!(later.pairing, paired.pairing);
    let worker = fixture.serve_next();
    cleanup.cancel().unwrap();
    worker.join().unwrap().unwrap();
    let worker = fixture.serve_next();
    drop(DirectConnection::connect(&fixture.endpoint(), &later, &credential).unwrap());
    let _ = worker.join().unwrap();
}

#[test]
fn paired_quic_authority_cannot_prepare_enroll_or_cancel_account_setup() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);
    let request = setup(&fixture, [94; 32], &credential);
    reserve(&fixture, &request);
    let Management::Setup {
        generation,
        pin,
        expected_policy,
        expected_enabled,
        endpoint,
        policy,
        operation,
        public_key,
        name,
    } = request.clone()
    else {
        panic!()
    };
    let worker = fixture.serve_next();
    let connection = connect(&fixture.endpoint(), &paired, &credential);
    for action in [
        Management::PrepareSetup {
            generation,
            pin: pin.clone(),
            expected_policy,
            expected_enabled,
            endpoint,
            policy,
            operation,
            public_key,
            name,
        },
        request.clone(),
        Management::CancelSetup {
            pin,
            operation,
            restore: None,
        },
    ] {
        assert!(matches!(
            manage(&connection, action),
            Err(DirectError::AuthenticationRefused)
        ));
    }
    drop(connection);
    let _ = worker.join().unwrap();
    assert!(matches!(
        fixture.management(request),
        Ok(ManagementReply::Setup(_))
    ));
}

#[test]
fn completed_cancellations_retire_capacity_and_reject_delayed_prepare_and_admission() {
    let mut fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let retired = setup(&fixture, [101; 32], &credential);
    for _ in 0..257 {
        let request = setup(&fixture, [101; 32], &credential);
        reserve(&fixture, &request);
        let Management::Setup { pin, operation, .. } = request else {
            panic!()
        };
        assert!(matches!(
            fixture.management(Management::CancelSetup {
                pin,
                operation,
                restore: None,
            }),
            Ok(ManagementReply::SetupCancelled { .. })
        ));
    }
    fixture.state.lock().unwrap().stop();
    fixture.state = host::State::open(&fixture.paths).unwrap();
    let Management::Setup {
        generation,
        pin,
        expected_policy,
        expected_enabled,
        endpoint,
        policy,
        operation,
        public_key,
        name,
    } = retired.clone()
    else {
        panic!()
    };
    assert!(matches!(
        fixture.management(Management::PrepareSetup {
            generation,
            pin,
            expected_policy,
            expected_enabled,
            endpoint,
            policy,
            operation,
            public_key,
            name
        }),
        Err(DirectError::AlreadyDecided)
    ));
    assert!(matches!(
        fixture.management(retired),
        Err(DirectError::AlreadyDecided)
    ));
    let next = setup(&fixture, [102; 32], &credential);
    reserve(&fixture, &next);
    assert!(matches!(
        fixture.management(next),
        Ok(ManagementReply::Setup(_))
    ));
}

#[test]
fn unknown_current_generation_requires_account_cancellation_to_fence_delayed_preparation() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let request = setup(&fixture, [103; 32], &credential);
    let Management::Setup {
        pin,
        operation,
        generation,
        expected_policy,
        expected_enabled,
        endpoint,
        policy,
        public_key,
        name,
    } = request
    else {
        panic!()
    };
    assert!(matches!(
        fixture.authenticate(
            &credential,
            wire::Action::Cancel {
                claim: operation,
                key: public_key
            }
        ),
        Err(DirectError::Expired)
    ));
    let mut future = operation;
    future[..8].copy_from_slice(&(generation + 1).to_be_bytes());
    assert!(matches!(
        fixture.management(Management::CancelSetup {
            pin: pin.clone(),
            operation: future,
            restore: None,
        }),
        Err(DirectError::Expired)
    ));
    assert!(matches!(
        fixture.management(Management::CancelSetup {
            pin: pin.clone(),
            operation,
            restore: None,
        }),
        Ok(ManagementReply::SetupCancelled { .. })
    ));
    assert!(matches!(
        fixture.management(Management::PrepareSetup {
            generation,
            pin,
            expected_policy,
            expected_enabled,
            endpoint,
            policy,
            operation,
            public_key,
            name
        }),
        Err(DirectError::AlreadyDecided)
    ));
    assert!(matches!(
        fixture.authenticate(
            &credential,
            wire::Action::Cancel {
                claim: operation,
                key: public_key
            }
        ),
        Ok(wire::Answer::Cancelled(None))
    ));
}

#[test]
fn configured_listener_survives_off_on_and_can_be_selected_before_network_access() {
    let mut fixture = Fixture::new();
    assert!(matches!(
        fixture.management(Management::SetPolicy {
            policy: None,
            enabled: true
        }),
        Err(DirectError::InvalidRequest)
    ));
    let policy = host::tests::reserve_policy(&fixture.state, std::net::Ipv4Addr::LOCALHOST.into());
    fixture
        .management(Management::SetPolicy {
            policy: Some(policy.clone()),
            enabled: false,
        })
        .unwrap();
    for enabled in [false, true, false, true, false] {
        let ManagementReply::Status(status) = fixture
            .management(Management::SetPolicy {
                policy: None,
                enabled,
            })
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(status.policy, Some(policy.clone()));
        assert_eq!(status.enabled, enabled);
        assert_eq!(
            status.listener,
            if enabled {
                ListenerState::Listening { addr: policy.bind }
            } else {
                ListenerState::Off
            }
        );
        fixture.state.lock().unwrap().stop();
        fixture.state = host::State::open(&fixture.paths).unwrap();
        let ManagementReply::Status(reopened) = fixture.management(Management::Status).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (reopened.policy, reopened.enabled),
            (Some(policy.clone()), enabled)
        );
    }
}

#[test]
fn dns_connections_reconnect_with_the_saved_name_and_require_the_original_pin() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);
    let port = Endpoint::from_url(&fixture.endpoint()).unwrap().port();
    let endpoint = format!("quic://localhost:{port}");
    for _ in 0..2 {
        let worker = fixture.serve_next();
        drop(connect(&endpoint, &paired, &credential));
        let _ = worker.join().unwrap();
    }
    let mut wrong = paired;
    wrong.pin.certificate[0] ^= 1;
    let worker = fixture.serve_next();
    assert!(matches!(
        DirectConnection::connect(&endpoint, &wrong, &credential),
        Err(DirectError::PinMismatch)
    ));
    let _ = worker.join().unwrap();
}

#[test]
fn setup_preserves_distinct_public_and_listener_ports_across_reopen_and_exact_replay() {
    let mut fixture = Fixture::new();
    let credential = DeviceCredential::generate().unwrap();
    let mut request = setup(&fixture, [104; 32], &credential);
    let Management::Setup {
        endpoint, policy, ..
    } = &mut request
    else {
        panic!()
    };
    let bind = policy.bind;
    let public_port = if bind.port() == 9443 { 9444 } else { 9443 };
    *endpoint = format!("quic://public.example:{public_port}");
    assert_ne!(public_port, bind.port());
    reserve(&fixture, &request);

    // A proxy/NAT endpoint and its exact upstream listener remain independently bound
    // when the durable reservation is reloaded before admission.
    fixture.state.lock().unwrap().stop();
    fixture.state = host::State::open(&fixture.paths).unwrap();
    for change_bind in [false, true] {
        let mut substituted = request.clone();
        let Management::Setup {
            endpoint, policy, ..
        } = &mut substituted
        else {
            panic!()
        };
        if change_bind {
            policy.bind.set_port(public_port);
        } else {
            *endpoint = format!("quic://other.example:{public_port}");
        }
        assert!(matches!(
            fixture.management(substituted),
            Err(DirectError::Substituted)
        ));
    }
    let ManagementReply::Setup(original) = fixture.management(request.clone()).unwrap() else {
        panic!()
    };
    fixture.state.lock().unwrap().stop();
    fixture.state = host::State::open(&fixture.paths).unwrap();
    let ManagementReply::Setup(repeated) = fixture.management(request).unwrap() else {
        panic!()
    };
    assert_eq!(repeated, original);
    let ManagementReply::Status(status) = fixture.management(Management::Status).unwrap() else {
        panic!()
    };
    assert_eq!(status.policy.unwrap().bind, bind);
    assert!(status.enabled);
}

#[test]
fn paired_administration_is_refused_without_changing_invitations_claims_or_devices() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);
    let other_key = DeviceCredential::generate().unwrap();
    let other = fixture.enroll(&other_key);
    let invitation = fixture.invite();
    let pending_key = DeviceCredential::generate().unwrap();
    let claim = fixture.claim(&invitation, &pending_key);
    let setup = setup(&fixture, [77; 32], &pending_key);
    let Management::Setup { pin, operation, .. } = &setup else {
        panic!()
    };
    let cancel = Management::CancelSetup {
        pin: pin.clone(),
        operation: *operation,
        restore: None,
    };
    let core = fixture.serve_next();
    let connection = connect(&fixture.endpoint(), &paired, &credential);
    // Observe the completed admission timestamp write before measuring admin effects.
    assert!(matches!(
        manage(&connection, Management::Status),
        Ok(ManagementReply::Status(_))
    ));
    let before = std::fs::read(fixture.paths.data.join("direct.json")).unwrap();
    for request in [
        Management::Invite { advertise: None },
        Management::Withdraw(invitation.id()),
        Management::Approve(claim.clone()),
        Management::Reject(claim.id),
        Management::Revoke {
            operation: crypto::random().unwrap(),
            target: other.pairing,
        },
        setup,
        cancel,
    ] {
        assert!(matches!(
            manage(&connection, request),
            Err(DirectError::AuthenticationRefused)
        ));
    }
    let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
    for policy in [
        None,
        Some(NetworkPolicy::new(occupied.local_addr().unwrap()).unwrap()),
    ] {
        let refused = connection
            .request(Operation::Direct(Management::SetPolicy {
                enabled: policy.is_some(),
                policy,
            }))
            .unwrap();
        let next = connection
            .request(Operation::Direct(Management::Status))
            .unwrap();
        assert!(matches!(
            refused.wait(),
            Ok(ReplyBody::Direct(Err(DirectError::AuthenticationRefused)))
        ));
        assert!(matches!(
            next.wait(),
            Ok(ReplyBody::Direct(Ok(ManagementReply::Status(_))))
        ));
        assert_eq!(
            before,
            std::fs::read(fixture.paths.data.join("direct.json")).unwrap(),
            "each refused policy must preserve the complete retained record",
        );
    }
    for request in [
        Management::Status,
        Management::Claims { invitation: None },
        Management::Devices,
    ] {
        assert!(manage(&connection, request).is_ok());
    }
    assert!(
        before == std::fs::read(fixture.paths.data.join("direct.json")).unwrap(),
        "refused administration must leave the complete retained record unchanged"
    );
    assert!(matches!(
        fixture.management(Management::Approve(claim)),
        Ok(ManagementReply::Approved(_))
    ));
    assert!(matches!(
        fixture.authenticate(&other_key, wire::Action::Connect { paired: other }),
        Ok(wire::Answer::Connected)
    ));
    drop(connection);
    let _ = core.join().unwrap();
}

#[cfg(feature = "client")]
struct WorkspaceCredential {
    key: [u8; 32],
    value: Mutex<Option<DeviceCredential>>,
}

#[cfg(feature = "client")]
impl spaceterm_client::CredentialStore for WorkspaceCredential {
    fn read(
        &self,
        key: &[u8; 32],
        interaction: spaceterm_client::Interaction,
    ) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, spaceterm_client::CredentialError> {
        assert_eq!(interaction, spaceterm_client::Interaction::Quiet);
        assert_eq!(*key, self.key);
        Ok(self
            .value
            .lock()
            .unwrap()
            .as_ref()
            .map(|key| zeroize::Zeroizing::new(key.expose_bytes().to_vec())))
    }

    fn insert(&self, _: &[u8; 32], _: &[u8]) -> Result<(), spaceterm_client::CredentialError> {
        Err(spaceterm_client::CredentialError::Unavailable)
    }

    fn remove(
        &self,
        _: &[u8; 32],
        _: spaceterm_client::Interaction,
    ) -> Result<(), spaceterm_client::CredentialError> {
        self.value.lock().unwrap().take();
        Ok(())
    }
}

#[cfg(feature = "client")]
fn paired_workspace_machine(
    fixture: &Fixture,
) -> (spaceterm_client::PairedMachine, Arc<WorkspaceCredential>) {
    use spaceterm_client::{Interaction, SavedConnection, StoreKind, UnpairState};

    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let saved = SavedConnection {
        name: "Paired Machine".into(),
        route: [1; 32],
        endpoint: fixture.endpoint(),
        paired: fixture.enroll(&credential),
        credential: [2; 32],
        credential_store: StoreKind::PrivateFile,
        unpair: UnpairState::Paired,
    };
    let credentials = Arc::new(WorkspaceCredential {
        key: saved.credential,
        value: Mutex::new(Some(credential)),
    });
    let connector = saved.connector(credentials.clone(), Interaction::Quiet, None);
    let machine = spaceterm_client::PairedMachine::new(
        &fixture.paths.identity,
        saved.route,
        saved.paired,
        connector,
        Arc::new(|| "Paired Client".into()),
        None,
        Arc::new(|| None),
    )
    .unwrap();
    (machine, credentials)
}

#[cfg(feature = "client")]
#[test]
fn paired_workspace_retry_keeps_the_original_after_a_lost_reply_and_reconnect() {
    use crate::hierarchy::{CreateControl, Mutation, Outcome, State, journal_writer};
    use crate::protocol::{Fatal, InventoryRevision};
    use spaceterm_client::workspace::EditError;

    struct Runtime {
        state: Arc<Mutex<State>>,
        outbox: Option<Outbox>,
        lose_reply: bool,
        retired: std::sync::mpsc::Sender<u64>,
    }
    impl PaneService for Runtime {
        fn admitted(&mut self, peer: &Peer, _: ClientName, outbox: Outbox) {
            let state = self.state.lock().unwrap();
            outbox
                .inventory(InventoryRevision {
                    inventory: state.inventory.clone(),
                    next_sequence: state.next_sequence(peer.client),
                })
                .unwrap();
            self.outbox = Some(outbox);
        }
        fn request(&mut self, peer: &Peer, _: RequestId, operation: Operation) -> Dispatch {
            let Operation::Mutate { sequence, mutation } = operation else {
                panic!("expected a Workspace mutation without a confirmation request");
            };
            let mut state = self.state.lock().unwrap();
            state
                .apply(peer.client, sequence, mutation, "/tmp".as_ref(), |_| true)
                .unwrap();
            let receipt = state.outcome(peer.client, sequence).unwrap().clone();
            let outbox = self.outbox.as_ref().unwrap();
            if std::mem::take(&mut self.lose_reply) {
                // The Core committed the edit. The connection ends before its reply leaves.
                outbox.goodbye(Fatal::Stalled).unwrap();
                return Dispatch::Deferred;
            }
            outbox
                .inventory(InventoryRevision {
                    inventory: state.inventory.clone(),
                    next_sequence: state.next_sequence(peer.client),
                })
                .unwrap();
            Dispatch::reply(Ok(ReplyBody::Outcome(receipt)))
        }
        fn input(&mut self, _: &Peer, _: Input) {}
        fn view(&mut self, _: &Peer, _: View) {}
        fn effect_done(&mut self, _: &Peer, _: EffectDone) {}
        fn acknowledge(&mut self, peer: &Peer, sequence: u64) {
            self.state
                .lock()
                .unwrap()
                .acknowledge(peer.client, sequence)
                .unwrap();
            self.retired.send(sequence).unwrap();
        }
        fn disconnected(&mut self, _: &Peer) {}
        fn shutdown(&mut self) -> Result<(), CoreError> {
            Ok(())
        }
    }

    let fixture = Fixture::new();
    let (machine, credentials) = paired_workspace_machine(&fixture);
    let retained = machine.clone();
    let authority = Arc::new(Mutex::new(State::empty()));
    let (retired, acknowledgements) = std::sync::mpsc::channel();
    let runtime = service(Runtime {
        state: Arc::clone(&authority),
        outbox: None,
        lose_reply: true,
        retired,
    });
    let open = || {
        let directory = crate::Directory::open(&fixture.root.join("client"), true).unwrap();
        machine
            .workspace_edits(journal_writer(directory).unwrap())
            .unwrap()
    };
    let mutation = Mutation::CreateWorkspace {
        name: "Original".into(),
        directory: None,
        control: CreateControl::Creator,
    };
    let until = || Instant::now() + Duration::from_secs(5);

    let first = fixture.serve_next_with(Arc::clone(&runtime));
    let mut editor = open();
    let failure = editor
        .submit(mutation, Instant::now() + Duration::from_secs(2))
        .unwrap_err();
    assert!(
        matches!(
            failure,
            EditError::Request(RequestError::Link(_)) | EditError::Unconfirmed
        ),
        "{failure:?}"
    );
    assert_eq!(editor.journal().pending().unwrap().sequence, 1);
    let original_receipt = {
        let state = authority.lock().unwrap();
        assert_eq!(state.inventory.workspaces.len(), 1);
        state.outcome(machine.paired().client, 1).unwrap().clone()
    };
    assert!(matches!(original_receipt.outcome, Outcome::Accepted { .. }));
    drop(editor);
    machine.disconnect();
    first.join().unwrap().unwrap();

    let second = fixture.serve_next_with(Arc::clone(&runtime));
    let mut editor = open();
    let receipt = editor.retry(until()).unwrap().unwrap();
    assert_eq!(receipt, original_receipt);
    assert_eq!(authority.lock().unwrap().inventory.workspaces.len(), 1);
    assert!(editor.journal().pending().is_none());
    assert_eq!(editor.journal().last().unwrap(), &receipt);

    // This connection has already published the recovered outcome's next offer.
    let replacement = editor
        .submit(
            Mutation::CreateWorkspace {
                name: "Replacement".into(),
                directory: None,
                control: CreateControl::Creator,
            },
            until(),
        )
        .unwrap();
    assert_eq!(replacement.sequence, 2);
    assert!(matches!(replacement.outcome, Outcome::Accepted { .. }));
    // The recovered outcome's acknowledgement is repeated ahead of the next edit.
    for sequence in [1, 1, 2] {
        assert_eq!(
            acknowledgements
                .recv_timeout(Duration::from_secs(2))
                .unwrap(),
            sequence
        );
    }
    machine.disconnect();
    second.join().unwrap().unwrap();
    assert!(
        authority
            .lock()
            .unwrap()
            .outcome(machine.paired().client, 2)
            .is_none()
    );
    drop(editor);
    drop(machine);
    let key = credentials.value.lock().unwrap().take().unwrap();
    let withdrawn = CoreError::from(DirectError::CredentialUnavailable);
    let server = fixture.serve_next();
    let bounded = retained.link_with_limit(&spaceterm_client::WaitLimit::new(until()));
    retained.disconnect();
    assert_eq!(bounded.err(), Some(withdrawn));
    let ordinary = retained.link();
    retained.disconnect();
    assert_eq!(ordinary.err(), Some(withdrawn));

    // The original pairing still admits work over QUIC if the credential is available.
    connect(&fixture.endpoint(), retained.paired(), &key).close();
    server.join().unwrap().unwrap();
}

#[cfg(feature = "client")]
#[test]
fn paired_workspace_cancels_a_stalled_admission_before_journaling() {
    use crate::hierarchy::{CreateControl, Mutation, journal_writer};
    use spaceterm_client::{WaitLimit, workspace::EditError};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    };

    let fixture = Fixture::new();
    let (machine, _) = paired_workspace_machine(&fixture);
    let directory = crate::Directory::open(&fixture.root.join("client"), true).unwrap();
    let mut editor = machine
        .workspace_edits(journal_writer(directory).unwrap())
        .unwrap();
    let (finish, hold_open) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let wait =
        WaitLimit::new(started + Duration::from_secs(4)).with_cancellation(Arc::clone(&cancel));
    std::thread::scope(|scope| {
        let state = &fixture.state;
        scope.spawn(move || {
            let mut stream = accept_raw(state);
            let challenge = state.lock().unwrap().challenge().unwrap();
            stream.send(&challenge).unwrap();
            let authentication: wire::Authentication = stream.receive().unwrap();
            let answer = state
                .lock()
                .unwrap()
                .authenticate(&challenge, &authentication);
            assert!(matches!(answer, Ok(wire::Answer::Connected)));
            stream.send(&answer).unwrap();
            let hello: spaceterm_client::protocol::admission::Hello =
                spaceterm_client::admission::Wire::new(&mut stream)
                    .read()
                    .unwrap();
            assert_eq!(hello.lane, crate::protocol::Lane::Work);
            cancel.store(true, Ordering::Release);
            let _ = hold_open.recv_timeout(Duration::from_secs(5));
        });
        let result = editor.submit(
            Mutation::CreateWorkspace {
                name: "Original".into(),
                directory: None,
                control: CreateControl::Creator,
            },
            wait,
        );
        let _ = finish.send(());
        assert_eq!(result, Err(EditError::Cancelled));
    });
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(editor.journal().pending().is_none());
}

#[test]
fn end_all_sessions_requires_account_local_admission_but_workspace_mutations_do_not() {
    #[derive(Default)]
    struct Effects {
        session_ended: bool,
        workspace_created: bool,
        requests: usize,
    }
    struct Runtime(Arc<Mutex<Effects>>);
    impl PaneService for Runtime {
        fn admitted(&mut self, _: &Peer, _: ClientName, _: Outbox) {}
        fn request(&mut self, _: &Peer, _: RequestId, operation: Operation) -> Dispatch {
            let mut effects = self.0.lock().unwrap();
            effects.requests += 1;
            match operation {
                Operation::Mutate {
                    mutation: crate::hierarchy::Mutation::EndAllSessions { .. },
                    ..
                } => effects.session_ended = true,
                Operation::Mutate {
                    mutation: crate::hierarchy::Mutation::CreateWorkspace { .. },
                    ..
                } => effects.workspace_created = true,
                _ => panic!("unexpected PaneService dispatch"),
            }
            Dispatch::reply(Ok(ReplyBody::Done))
        }
        fn input(&mut self, _: &Peer, _: Input) {}
        fn view(&mut self, _: &Peer, _: View) {}
        fn effect_done(&mut self, _: &Peer, _: EffectDone) {}
        fn acknowledge(&mut self, _: &Peer, _: u64) {}
        fn disconnected(&mut self, _: &Peer) {}
        fn shutdown(&mut self) -> Result<(), CoreError> {
            Ok(())
        }
    }
    let fixture = Fixture::new();
    fixture.enable();
    let key = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&key);
    let effects = Arc::new(Mutex::new(Effects::default()));
    let runtime = service(Runtime(Arc::clone(&effects)));
    let core = fixture.serve_next_with(Arc::clone(&runtime));
    let connection = connect(&fixture.endpoint(), &paired, &key);
    let end = || Operation::Mutate {
        sequence: 1,
        mutation: crate::hierarchy::Mutation::EndAllSessions {
            confirmation: crate::hierarchy::CloseInventory {
                boot: [1; 32],
                sessions: vec![crate::hierarchy::ConfirmedPane {
                    id: [2; 32],
                    session: Some([3; 32]),
                }],
                controls: Vec::new(),
            },
        },
    };
    assert!(matches!(
        request(&connection, end()),
        Err(RequestError::Refused(Refusal::Unsupported))
    ));
    {
        let effects = effects.lock().unwrap();
        assert!(!effects.session_ended);
        assert_eq!(effects.requests, 0);
    }
    assert!(matches!(
        request(
            &connection,
            Operation::Mutate {
                sequence: 1,
                mutation: crate::hierarchy::Mutation::CreateWorkspace {
                    name: "Remote Workspace".into(),
                    directory: None,
                    control: crate::hierarchy::CreateControl::Creator,
                },
            }
        ),
        Ok(ReplyBody::Done)
    ));
    assert!(effects.lock().unwrap().workspace_created);
    let (local, local_worker) = fixture.serve_local_with(Arc::clone(&runtime));
    assert!(matches!(request(&local, end()), Ok(ReplyBody::Done)));
    {
        let effects = effects.lock().unwrap();
        assert!(effects.session_ended);
        assert_eq!(effects.requests, 2);
    }
    drop(local);
    local_worker.join().unwrap();
    drop(connection);
    let _ = core.join().unwrap();
}

#[cfg(feature = "client")]
#[test]
fn concurrent_shared_links_of_one_pairing_each_admit_and_answer() {
    use crate::MachineConnection;
    use std::sync::Barrier;

    struct Connector {
        endpoint: String,
        paired: PairedDevice,
        credential: Arc<DeviceCredential>,
        admitted: Arc<Barrier>,
    }
    impl DirectConnector for Connector {
        fn connect(&self) -> Result<DirectConnection, DirectError> {
            let result = DirectConnection::connect(&self.endpoint, &self.paired, &self.credential);
            // Both handles finish QUIC authentication before either starts admission.
            self.admitted.wait();
            result
        }
    }

    let fixture = Fixture::new();
    fixture.enable();
    let credential = Arc::new(DeviceCredential::generate().unwrap());
    let paired = fixture.enroll(&credential);
    let endpoint = fixture.endpoint();
    // More cycles than the registry holds at once exercise unregistration.
    for _ in 0..68 {
        let admitted = Arc::new(Barrier::new(2));
        let handles: Vec<_> = (0..2)
            .map(|route| {
                MachineConnection::direct(
                    &paired.pin.build,
                    [42 + route; 32],
                    paired.clone(),
                    Arc::new(Connector {
                        endpoint: endpoint.clone(),
                        paired: paired.clone(),
                        credential: Arc::clone(&credential),
                        admitted: Arc::clone(&admitted),
                    }),
                )
                .unwrap()
            })
            .collect();
        let hosts = [fixture.serve_next(), fixture.serve_next()];
        let workers: Vec<_> = handles
            .into_iter()
            .map(|core| {
                std::thread::spawn(move || {
                    core.refresh()?;
                    // A live shared link answers without another connection.
                    let link = core.link()?;
                    match request(&link, Operation::Direct(Management::Status)) {
                        Ok(ReplyBody::Direct(Ok(ManagementReply::Status(_)))) => Ok(()),
                        _ => Err(CoreError::Protocol),
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap().unwrap();
        }
        for host in hosts {
            let _ = host.join().unwrap();
        }
    }
}

/// While SpaceTerm Core restarts, its link ends and the next link has no facts yet. The shared
/// handle keeps the facts that said it restarts until another link's facts arrive.
#[cfg(feature = "client")]
#[test]
fn a_shared_handle_keeps_the_restart_facts_until_the_next_link_reports_newer_ones() {
    use crate::MachineConnection;
    use crate::client::PairedClients;
    use crate::protocol::capability::Unavailable;
    use crate::protocol::version::{Incompatible, ProtocolVersion, SERVICE, WORK};
    use crate::update::facts::{self, UpdateCheck, UpdateFacts, Version};
    use crate::update::source::FactsSource;

    /// Facts that never change.
    struct Fixed(UpdateFacts);
    impl FactsSource for Fixed {
        fn facts(&self) -> UpdateFacts {
            self.0.clone()
        }
        fn wait(&self, _: u64, timeout: Duration) -> Option<UpdateFacts> {
            std::thread::sleep(timeout);
            Some(self.0.clone())
        }
    }
    let fixture = Fixture::new();
    let (machine, _) = paired_workspace_machine(&fixture);
    let paths = fixture.paths.clone();
    let clients = PairedClients::new(move || MachineConnection::with_paths(paths.clone()));
    clients.prepare().unwrap();
    let core = clients.bind(machine.clone()).unwrap();
    let lane = crate::service::lane::tests::serving(&fixture.paths);
    let serve = |work: ProtocolVersion, operation: Option<facts::Operation>| {
        let mut environment = fixture.environment(service(Refusing));
        environment.versions.work = work;
        environment.lane = Some(Arc::clone(&lane));
        environment.facts = Some(Arc::new(Fixed(UpdateFacts {
            revision: 1,
            platform: crate::update::facts::HOST_PLATFORM,
            running: Version::parse("1.4.0").unwrap(),
            pending: None,
            sessions: 0,
            operation,
            check: UpdateCheck::Never,
            skipped: None,
            last_failure: None,
        })));
        let state = Arc::clone(&fixture.state);
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let accepted = state.lock().unwrap().accept();
                if let Some((stream, generation)) = accepted {
                    let (waker, wake) = Waker::new().unwrap();
                    return host::serve(
                        stream,
                        generation,
                        state,
                        &environment,
                        waker,
                        wake,
                        &host::LaneStop::default(),
                    );
                }
                assert!(Instant::now() < deadline, "QUIC accept deadline");
                std::thread::sleep(Duration::from_millis(2));
            }
        })
    };
    let operation =
        |core: &MachineConnection| core.update_facts().map(|facts| facts.operation.clone());
    let until = |core: &MachineConnection, expected: Option<Option<facts::Operation>>| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while operation(core) != expected {
            assert!(Instant::now() < deadline, "{:?}", operation(core));
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let restarting = facts::Operation::Restarting {
        to: Version::parse("1.5.0").unwrap(),
    };
    // A Core a minor ahead selects this build's version, as any Core of its major does.
    let newer_minor = ProtocolVersion {
        major: WORK.major,
        minor: WORK.minor + 1,
    };
    let incompatible = ProtocolVersion {
        major: WORK.major + 1,
        minor: 0,
    };
    let first = serve(WORK, Some(restarting.clone()));
    let shared = machine.link().unwrap();
    assert_eq!(shared.work(), Some(WORK));
    until(&core, Some(Some(restarting.clone())));

    let service = serve(incompatible, None);
    let session = core.service_lane().unwrap().session().unwrap();
    assert_eq!(session.selected(), SERVICE);
    drop(session);
    service.join().unwrap().unwrap();

    let other = serve(newer_minor, None);
    let independent = core.connect(Arc::new(|_| {})).unwrap();
    assert_eq!(independent.work(), Some(WORK));
    assert_eq!(core.core_versions().unwrap().work, newer_minor);
    assert_eq!(core.capabilities().work(), Ok(WORK));
    assert_eq!(machine.refresh().unwrap().work, WORK);
    assert_eq!(core.refresh().unwrap().work, WORK);
    independent.close();
    other.join().unwrap().unwrap();

    let refused = serve(incompatible, None);
    let refusal = CoreError::IncompatibleProtocol(Incompatible::CallerTooOld);
    assert_eq!(core.connect(Arc::new(|_| {})).err(), Some(refusal));
    assert_eq!(refused.join().unwrap(), Err(refusal));
    assert_eq!(core.core_versions().unwrap().work, incompatible);
    assert_eq!(core.capabilities().work(), Ok(WORK));
    assert_eq!(core.capabilities().service(), Ok(SERVICE));
    assert_eq!(core.refresh().unwrap().work, WORK);

    // The restart ends the link.
    core.disconnect();
    assert!(core.live_link().is_none());
    assert_eq!(core.capabilities().work(), Err(Unavailable::ClientTooOld));
    assert_eq!(core.capabilities().service(), Ok(SERVICE));
    assert_eq!(operation(&core), Some(Some(restarting)));
    let _ = first.join().unwrap();
    // The next link's facts replace them.
    let second = serve(newer_minor, None);
    assert_eq!(core.link().unwrap().work(), Some(WORK));
    assert_eq!(core.capabilities().work(), Ok(WORK));
    until(&core, Some(None));
    core.disconnect();
    assert_eq!(core.capabilities().work(), Err(Unavailable::NotConnected));
    assert_eq!(
        operation(&core),
        None,
        "facts without a restart stay with their link"
    );
    let _ = second.join().unwrap();
}

#[test]
fn an_unresponsive_core_port_is_a_transport_failure() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);
    let unresponsive = UdpSocket::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("quic://{}", unresponsive.local_addr().unwrap());
    assert_eq!(
        DirectConnection::connect_until(
            &endpoint,
            &paired,
            &credential,
            Instant::now() + Duration::from_millis(100),
        )
        .err(),
        Some(DirectError::Transport)
    );
}

mod quic_connections {
    use super::*;

    /// A request the refusing service answers without effect.
    fn nothing() -> Operation {
        Operation::ReleaseAttachment {
            attachment: crate::attachments::Attachment {
                workspace: [1; 32],
                generation: 1,
            },
        }
    }

    fn connect_quic(
        endpoint: &str,
        paired: &PairedDevice,
        credential: &DeviceCredential,
    ) -> CoreLink {
        let connection = DirectConnection::connect(endpoint, paired, credential).unwrap();
        admitted(connection, &paired.client, "Test", paired).unwrap()
    }

    /// The client's TLS certificate proves its key. Proofs signed by an enrolled credential do not
    /// admit a connection whose certificate is another device's.
    #[test]
    fn quic_refuses_a_device_proof_from_another_certificate() {
        let fixture = Fixture::new();
        fixture.enable();
        let credential = DeviceCredential::generate().unwrap();
        let paired = fixture.enroll(&credential);
        let other = DeviceCredential::generate().unwrap();
        let core = fixture.serve_next_with(service(Refusing));
        let mut stream = quic::dial_until(&fixture.endpoint(), &paired.pin, &other, None).unwrap();
        let answer = client::exchange_on(
            &mut stream,
            &paired.pin,
            &credential,
            wire::Action::Connect {
                paired: paired.clone(),
            },
            None,
            None,
        );
        assert_eq!(answer.err(), Some(DirectError::AuthenticationRefused));
        core.join().unwrap().unwrap();
    }

    #[test]
    fn a_device_certificate_names_the_device_key() {
        let credential = DeviceCredential::generate().unwrap();
        let certificate = quic::tests_certificate(credential.expose_bytes());
        assert_eq!(
            quic::certificate_key(&certificate),
            Some(credential.public_key().unwrap())
        );
    }

    /// A raw frame of `kind` with `size` bytes in all, its body filled with `fill`.
    fn raw(kind: crate::protocol::Kind, size: usize, fill: u8) -> Vec<u8> {
        let mut frame = vec![fill; size];
        let len = (size - 4) as u32;
        frame[..4].copy_from_slice(&len.to_be_bytes());
        frame[4] = kind as u8;
        frame
    }

    /// Drives `carrier` until it has received `count` frames or `deadline` passes.
    fn receive_frames(
        carrier: &mut dyn crate::connection::carrier::Carrier,
        count: usize,
        deadline: Instant,
    ) -> Vec<crate::protocol::RawFrame> {
        let mut frames = Vec::new();
        while frames.len() < count {
            match carrier.receive() {
                Ok(Some(frame)) => frames.push(frame),
                Ok(None) => {
                    carrier.flush().unwrap();
                    let readiness = carrier.readiness();
                    let until = readiness.deadline.map_or(deadline, |at| at.min(deadline));
                    crate::connection::io::wait_fd(readiness.read, false, until);
                    assert!(Instant::now() < deadline, "frames did not arrive");
                }
                Err(_) => break,
            }
        }
        frames
    }

    /// Offers `frames` in order and drives `carrier` until the peer has them, then closes.
    fn send_frames(
        carrier: &mut dyn crate::connection::carrier::Carrier,
        frames: Vec<(Vec<u8>, crate::connection::carrier::Priority)>,
        deadline: Instant,
    ) {
        use crate::connection::carrier::Offer;
        let mut queue = frames.into_iter();
        let mut held = queue.next();
        loop {
            while let Some((frame, priority)) = &held {
                if carrier.offer(frame, *priority).unwrap() != Offer::Accepted {
                    break;
                }
                held = queue.next();
            }
            let pending = carrier.flush().unwrap().pending;
            if held.is_none() && !pending {
                break;
            }
            let readiness = carrier.readiness();
            let until = readiness.deadline.map_or(deadline, |at| at.min(deadline));
            crate::connection::io::wait_fd(readiness.read, false, until);
            let _ = carrier.receive();
            assert!(Instant::now() < deadline, "frames did not leave");
        }
        carrier.close();
        while carrier.flush().is_ok_and(|flush| flush.pending) && Instant::now() < deadline {
            let readiness = carrier.readiness();
            let until = readiness.deadline.map_or(deadline, |at| at.min(deadline));
            crate::connection::io::wait_fd(readiness.read, false, until);
        }
    }

    /// A client acknowledges the server's answer as it arrives, so the server may close before
    /// the client reads it. The client still reads the answer, as the pairing exchange's final
    /// answer must arrive.
    #[test]
    fn an_answer_that_arrived_before_the_machines_close_is_still_read() {
        let fixture = Fixture::new();
        let (listener, endpoint) = listener(&fixture.state);
        let pin = fixture.state.lock().unwrap().pin.clone();
        let core = std::thread::spawn(move || {
            let mut stream = accept_from(&listener);
            stream.send(&"open").unwrap();
            stream.send(&"answer").unwrap();
            // Dropping the stream closes the connection.
        });
        let credential = DeviceCredential::generate().unwrap();
        let mut stream = quic::dial_until(&endpoint, &pin, &credential, None).unwrap();
        core.join().unwrap();
        assert_eq!(stream.receive::<String>().unwrap(), "open");
        assert_eq!(stream.receive::<String>().unwrap(), "answer");
        assert_eq!(
            stream.receive::<String>().err(),
            Some(DirectError::Transport)
        );
    }

    /// The server writes L0 before L1, so without the client's rule a goodbye written after a
    /// large frame would arrive first.
    #[test]
    fn a_goodbye_never_overtakes_a_frame_in_flight() {
        use crate::connection::carrier::Priority;
        use crate::protocol::Kind;
        let fixture = Fixture::new();
        let (listener, endpoint) = listener(&fixture.state);
        let pin = fixture.state.lock().unwrap().pin.clone();
        let large = raw(Kind::Frame, crate::protocol::limits::MAX_FRAME_BYTES, 7);
        let goodbye = crate::protocol::frame::encode_core(&crate::protocol::CoreMessage::Goodbye(
            crate::protocol::Fatal::Stopping,
        ))
        .unwrap()
        .frames
        .remove(0);
        let sent = (large.clone(), goodbye.clone());
        let core = std::thread::spawn(move || {
            let mut stream = accept_from(&listener);
            stream.send(&"open").unwrap();
            let mut carrier = stream.into_carrier();
            send_frames(
                &mut carrier,
                vec![(sent.0, Priority::L1), (sent.1, Priority::L0)],
                Instant::now() + Duration::from_secs(10),
            );
        });
        let credential = DeviceCredential::generate().unwrap();
        let mut stream = quic::dial_until(&endpoint, &pin, &credential, None).unwrap();
        assert_eq!(stream.receive::<String>().unwrap(), "open");
        let mut carrier = stream.into_carrier();
        let frames = receive_frames(&mut carrier, 2, Instant::now() + Duration::from_secs(10));
        let kinds: Vec<u8> = frames.iter().map(|frame| frame.kind).collect();
        assert_eq!(kinds, [Kind::Frame as u8, Kind::Goodbye as u8]);
        core.join().unwrap();
    }

    /// The client writes every level on one stream in the order it offers frames, so a
    /// cancellation never overtakes its request and later input never overtakes an earlier
    /// native effect completion.
    #[test]
    fn client_frames_arrive_in_the_order_offered() {
        use crate::connection::carrier::Priority;
        use crate::protocol::Kind;
        let fixture = Fixture::new();
        let (listener, endpoint) = listener(&fixture.state);
        let pin = fixture.state.lock().unwrap().pin.clone();
        let core = std::thread::spawn(move || {
            let mut stream = accept_from(&listener);
            stream.send(&"open").unwrap();
            let mut carrier = stream.into_carrier();
            receive_frames(&mut carrier, 4, Instant::now() + Duration::from_secs(10))
                .iter()
                .map(|frame| frame.kind)
                .collect::<Vec<_>>()
        });
        let credential = DeviceCredential::generate().unwrap();
        let mut stream = quic::dial_until(&endpoint, &pin, &credential, None).unwrap();
        assert_eq!(stream.receive::<String>().unwrap(), "open");
        let mut carrier = stream.into_carrier();
        send_frames(
            &mut carrier,
            vec![
                (raw(Kind::Request, 60 * 1024, 1), Priority::L0),
                (raw(Kind::Cancel, 64, 2), Priority::L1),
                (raw(Kind::EffectDone, 16 * 1024, 3), Priority::L1),
                (raw(Kind::Input, 64, 4), Priority::L0),
            ],
            Instant::now() + Duration::from_secs(10),
        );
        assert_eq!(
            core.join().unwrap(),
            [
                Kind::Request as u8,
                Kind::Cancel as u8,
                Kind::EffectDone as u8,
                Kind::Input as u8
            ]
        );
    }

    /// An admitted client carrier, before its link starts, so a test can move it.
    fn admitted_carrier(
        endpoint: &str,
        paired: &PairedDevice,
        credential: &DeviceCredential,
    ) -> crate::connection::quic::QuicCarrier {
        let mut stream = quic::dial_until(endpoint, &paired.pin, credential, None).unwrap();
        let answer = client::exchange_on(
            &mut stream,
            &paired.pin,
            credential,
            wire::Action::Connect {
                paired: paired.clone(),
            },
            None,
            None,
        );
        assert!(matches!(answer, Ok(wire::Answer::Connected)));
        crate::protocol::admit_transport(
            &mut stream,
            (&paired.client, &"Test".into()),
            &paired.pin.core,
            &paired.pin.build,
        )
        .unwrap();
        stream.into_carrier()
    }

    /// A switch between networks, or a route that now prefers another local address, moves the
    /// client to a new socket and source port. The server validates the new path; the session
    /// continues without a second admission.
    #[test]
    fn a_client_on_a_new_socket_keeps_its_session_without_admission() {
        use crate::connection::carrier::Carrier;
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Admissions(Arc<AtomicUsize>);
        impl PaneService for Admissions {
            fn admitted(&mut self, _: &Peer, _: ClientName, _: Outbox) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            fn request(&mut self, _: &Peer, _: RequestId, _: Operation) -> Dispatch {
                Dispatch::reply(Err(Refusal::Unsupported))
            }
            fn input(&mut self, _: &Peer, _: Input) {}
            fn view(&mut self, _: &Peer, _: View) {}
            fn effect_done(&mut self, _: &Peer, _: EffectDone) {}
            fn acknowledge(&mut self, _: &Peer, _: u64) {}
            fn disconnected(&mut self, _: &Peer) {}
            fn shutdown(&mut self) -> Result<(), CoreError> {
                Ok(())
            }
        }
        let fixture = Fixture::new();
        fixture.enable();
        let credential = DeviceCredential::generate().unwrap();
        let paired = fixture.enroll(&credential);
        let admissions = Arc::new(AtomicUsize::new(0));
        let core = fixture.serve_next_with(service(Admissions(Arc::clone(&admissions))));
        let mut carrier = admitted_carrier(&fixture.endpoint(), &paired, &credential);
        let before = carrier.local_address().unwrap();
        carrier.prefer_sources(|_| Some(std::net::Ipv4Addr::new(127, 0, 0, 2).into()));
        carrier.flush().unwrap();
        assert_ne!(carrier.local_address().unwrap().port(), before.port());
        let rebind = carrier.rebinder();
        let link = spawn_link(Box::new(carrier), Arc::new(|_| {})).unwrap();
        assert!(matches!(
            request(&link, nothing()),
            Err(RequestError::Refused(Refusal::Unsupported))
        ));
        for _ in 0..3 {
            rebind.store(true, Ordering::Release);
            for _ in 0..5 {
                assert!(matches!(
                    request(&link, nothing()),
                    Err(RequestError::Refused(Refusal::Unsupported))
                ));
            }
        }
        assert_eq!(admissions.load(Ordering::SeqCst), 1);
        assert_eq!(link.health(), crate::connection::link::Health::Live);
        drop(link);
        let _ = core.join().unwrap();
    }

    /// A certificate whose subject key is ECDSA proves nothing about an Ed25519 key it carries
    /// elsewhere, and a handshake signed with ECDSA does not authenticate a device.
    #[test]
    fn an_ecdsa_certificate_cannot_claim_an_embedded_device_key() {
        let fixture = Fixture::new();
        fixture.enable();
        let credential = DeviceCredential::generate().unwrap();
        let victim = credential.public_key().unwrap();
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params =
            rcgen::CertificateParams::new(vec![crate::connection::quic::MACHINE_NAME.into()])
                .unwrap();
        let mut embedded = vec![
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        embedded.extend_from_slice(&victim);
        params.custom_extensions = vec![rcgen::CustomExtension::from_oid_content(
            &[1, 3, 6, 1, 4, 1, 99999, 1],
            embedded.clone(),
        )];
        let certificate = params.self_signed(&pair).unwrap().der().clone();
        assert!(
            certificate
                .windows(embedded.len())
                .any(|window| window == embedded.as_slice()),
            "the certificate carries the victim's key as Ed25519 SubjectPublicKeyInfo bytes"
        );
        assert_eq!(quic::certificate_key(&certificate), None);

        let (listener, endpoint) = listener(&fixture.state);
        let pin = fixture.state.lock().unwrap().pin.clone();
        let core = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(mut stream) = listener.accept() {
                    return stream.handshake(deadline).is_ok();
                }
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(pair.serialize_der().into());
        let seen = Arc::new(quic::Verification::default());
        let config = quic::presenting(&pin, certificate, key, Arc::clone(&seen)).unwrap();
        let address = Endpoint::from_url(&endpoint)
            .unwrap()
            .resolve(Instant::now() + Duration::from_secs(5))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        assert!(QuicStream::connect(config, &address, deadline, &seen.verified).is_err());
        assert!(
            !core.join().unwrap(),
            "the server must refuse the handshake"
        );
    }

    /// An Initial packet from an address the server has not seen answer a retry creates no
    /// connection and takes no slot, so spoofed sources cannot hold them. A real client still
    /// connects through the retry.
    #[test]
    fn an_unvalidated_initial_gets_a_retry_and_takes_no_slot() {
        let fixture = Fixture::new();
        let (listener, endpoint) = listener(&fixture.state);
        let pin = fixture.state.lock().unwrap().pin.clone();
        let credential = DeviceCredential::generate().unwrap();
        let address = Endpoint::from_url(&endpoint)
            .unwrap()
            .resolve(Instant::now() + Duration::from_secs(5))
            .unwrap()[0];
        // A client's first Initial packet, sent from a socket that never answers.
        let config = quic::presenting(
            &pin,
            quic::tests_certificate(credential.expose_bytes()).into(),
            rustls::pki_types::PrivateKeyDer::Pkcs8(credential.expose_bytes().to_vec().into()),
            Arc::default(),
        )
        .unwrap();
        let mut client = noq_proto::Endpoint::new(Arc::default(), None, true);
        let (_, mut connection) = client
            .connect(Instant::now(), config, address, "spaceterm.invalid")
            .unwrap();
        let mut initial = Vec::new();
        let transmit = connection
            .poll_transmit(Instant::now(), std::num::NonZeroUsize::MIN, &mut initial)
            .unwrap();
        let spoofer = UdpSocket::bind("127.0.0.1:0").unwrap();
        spoofer
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        for _ in 0..40 {
            spoofer.send_to(&initial[..transmit.size], address).unwrap();
        }
        let mut reply = [0; 2048];
        let (count, _) = spoofer.recv_from(&mut reply).unwrap();
        // A long header whose type bits name Retry.
        assert!(
            count > 0 && reply[0] & 0xf0 == 0xf0,
            "the answer is a retry"
        );
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            listener.accept().is_none(),
            "no connection waits for a slot"
        );

        let core = std::thread::spawn(move || {
            let mut accepted = accept_from(&listener);
            accepted.send(&"open").unwrap();
            accepted
        });
        let mut stream = quic::dial_until(&endpoint, &pin, &credential, None).unwrap();
        assert_eq!(stream.receive::<String>().unwrap(), "open");
        drop(core.join().unwrap());
    }

    /// Turning Network Access off and on at the same address while a client is connected takes the
    /// listener back instead of binding a socket the old connection still holds, and that
    /// connection still receives its goodbye.
    #[test]
    fn toggling_network_access_with_a_connected_client_keeps_the_listener() {
        let fixture = Fixture::new();
        fixture.enable();
        let credential = DeviceCredential::generate().unwrap();
        let paired = fixture.enroll(&credential);
        let endpoint = fixture.endpoint();
        let core = fixture.serve_next();
        let link = connect(&endpoint, &paired, &credential);
        assert!(matches!(
            request(&link, nothing()),
            Err(RequestError::Refused(Refusal::Unsupported))
        ));
        let ManagementReply::Status(status) = fixture.management(Management::Status).unwrap()
        else {
            panic!()
        };
        for enabled in [false, true] {
            fixture
                .management(Management::SetPolicy {
                    enabled,
                    policy: status.policy.clone(),
                })
                .unwrap();
        }
        let ManagementReply::Status(after) = fixture.management(Management::Status).unwrap() else {
            panic!()
        };
        assert_eq!(after.listener, status.listener);
        assert_eq!(
            ended(&link),
            LinkError::Goodbye(crate::protocol::Fatal::Revoked)
        );
        drop(link);
        let _ = core.join().unwrap();
        let core = fixture.serve_next();
        let link = connect(&endpoint, &paired, &credential);
        assert!(matches!(
            request(&link, nothing()),
            Err(RequestError::Refused(Refusal::Unsupported))
        ));
        drop(link);
        let _ = core.join().unwrap();
    }

    /// Frames of every level and the bytes of a file that QUIC took and never sent leave with a
    /// connection that only stops receiving. A connection that is cut off sends none of them, only
    /// its close, which tells the client why, also when the first close is lost.
    #[test]
    fn a_connection_cut_off_sends_nothing_it_still_holds_but_its_reason() {
        use crate::connection::carrier::{Carrier, CarrierError, Offer, Priority};
        use crate::protocol::Kind;
        use spaceterm_client::connection::data::{DataRead, DataStreams, DataWrite};
        use std::sync::atomic::Ordering;
        // More than the first flight of packets, and all of it within the client's first credit.
        const SIZE: usize = 18 * 1024;
        for (cut, lost) in [(false, false), (true, false), (true, true)] {
            let fixture = Fixture::new();
            let (listener, endpoint) = listener(&fixture.state);
            let core = Endpoint::from_url(&endpoint)
                .unwrap()
                .resolve(Instant::now() + Duration::from_secs(5))
                .unwrap()[0];
            let relay = Relay::new(core);
            let pin = fixture.state.lock().unwrap().pin.clone();
            let credential = DeviceCredential::generate().unwrap();
            let relayed = format!("quic://{}", relay.address);
            let dialing = std::thread::spawn(move || {
                let mut stream = quic::dial_until(&relayed, &pin, &credential, None).unwrap();
                assert_eq!(stream.receive::<String>().unwrap(), "open");
                stream.into_carrier()
            });
            let mut stream = accept_from(&listener);
            stream.send(&"open").unwrap();
            let mut carrier = stream.into_carrier();
            let mut client = dialing.join().unwrap();
            // The client lets the server open data streams.
            client.enable(4);
            client.flush().unwrap();
            carrier.enable(4);
            let deadline = Instant::now() + Duration::from_secs(10);
            let file = loop {
                let _ = carrier.receive().unwrap();
                if let Some(file) = carrier.open() {
                    break file;
                }
                assert!(Instant::now() < deadline, "no credit for a data stream");
                crate::connection::io::wait_fd(
                    carrier.readiness().read,
                    false,
                    Instant::now() + Duration::from_millis(20),
                );
            };

            // QUIC takes all of it. The first flush puts at most a few packets on the way.
            for (kind, priority) in [
                (Kind::Frame, Priority::L0),
                (Kind::Frame, Priority::L1),
                (Kind::BulkReply, Priority::L2),
            ] {
                let frame = raw(kind, SIZE, 7);
                assert_eq!(carrier.offer(&frame, priority).unwrap(), Offer::Accepted);
            }
            let bytes = vec![9; 8 * 1024];
            // The stream's first write only names the stream.
            assert_eq!(carrier.write(file, &bytes), DataWrite::Wrote(0));
            assert_eq!(carrier.write(file, &bytes), DataWrite::Wrote(bytes.len()));
            carrier.finish(file);
            // The carrier accepted everything, which says nothing about its delivery.
            carrier.flush().unwrap();

            // Those packets pass the relay, so the next one it sees is the close.
            std::thread::sleep(Duration::from_millis(50));
            relay.lose_next.store(lost, Ordering::Release);
            if cut {
                carrier.sever().cut_off();
                assert_eq!(
                    carrier.offer(&raw(Kind::Frame, 64, 1), Priority::L0),
                    Err(CarrierError::Closed)
                );
                assert_eq!(carrier.flush().err(), Some(CarrierError::Closed));
                drop(carrier);
            } else {
                carrier.sever().sever();
                std::thread::spawn(move || {
                    spaceterm_client::connection::io::drain(
                        &mut carrier,
                        &crate::connection::io::Waker::new().unwrap().0,
                    );
                });
            }

            let mut frames = 0;
            let (mut received, mut whole) = (Vec::new(), false);
            let mut incoming = None;
            let ended = loop {
                let next = client.receive();
                if let Some(stream) = incoming.or_else(|| client.accept()) {
                    incoming = Some(stream);
                    while !whole {
                        match client.read(stream, &mut received, SIZE) {
                            DataRead::Bytes => {}
                            DataRead::Ended => whole = true,
                            DataRead::Blocked | DataRead::Abandoned => break,
                        }
                    }
                }
                match next {
                    Ok(Some(_)) => {
                        frames += 1;
                        continue;
                    }
                    Ok(None) => {}
                    Err(error) => break error,
                }
                let _ = client.flush();
                assert!(Instant::now() < deadline, "the connection never closed");
                let readiness = client.readiness();
                let until = readiness.deadline.map_or(deadline, |at| at.min(deadline));
                crate::connection::io::wait_fd(readiness.read, false, until);
            };
            if cut {
                assert_eq!(ended, CarrierError::Revoked, "lost: {lost}");
                assert_eq!(frames, 0, "lost: {lost}");
                assert!(!whole && received.len() < bytes.len(), "lost: {lost}");
            } else {
                assert_eq!(ended, CarrierError::Closed);
                assert_eq!(frames, 3);
                assert!(whole && received == bytes);
            }
            assert!(!relay.lose_next.load(Ordering::Acquire), "nothing was lost");
        }
    }

    /// A server and a client connection on loopback, both admitted to nothing. The listener must
    /// outlive the server's connection.
    fn carriers(
        fixture: &Fixture,
    ) -> (
        QuicListener,
        crate::connection::quic::QuicCarrier,
        crate::connection::quic::QuicCarrier,
    ) {
        let (listener, endpoint) = listener(&fixture.state);
        let pin = fixture.state.lock().unwrap().pin.clone();
        let credential = DeviceCredential::generate().unwrap();
        let dialing = std::thread::spawn(move || {
            let mut stream = quic::dial_until(&endpoint, &pin, &credential, None).unwrap();
            assert_eq!(stream.receive::<String>().unwrap(), "open");
            stream.into_carrier()
        });
        let mut stream = accept_from(&listener);
        stream.send(&"open").unwrap();
        (listener, stream.into_carrier(), dialing.join().unwrap())
    }

    /// A cut-off waits for a datagram that passed the check and has not reached the socket yet, so
    /// none leaves once it returned.
    #[test]
    fn a_cut_off_waits_for_the_datagram_being_sent() {
        use crate::connection::carrier::{Carrier, Priority};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let fixture = Fixture::new();
        let (_listener, mut carrier, _client) = carriers(&fixture);
        let sever = carrier.sever();
        let sent = Arc::new(AtomicUsize::new(0));
        let (sending, reached) = std::sync::mpsc::channel();
        let counted = Arc::clone(&sent);
        let writer = std::thread::spawn(move || {
            let frame = raw(crate::protocol::Kind::Frame, 64 * 1024, 7);
            carrier.offer(&frame, Priority::L1).unwrap();
            spaceterm_client::connection::quic::BEFORE_SEND.set(Some(Box::new(move || {
                let _ = sending.send(());
                // Long enough for the cut-off below to overtake this send if nothing stops it.
                std::thread::sleep(Duration::from_millis(100));
                counted.fetch_add(1, Ordering::SeqCst);
            })));
            let _ = carrier.flush();
            carrier
        });
        reached.recv_timeout(Duration::from_secs(5)).unwrap();
        sever.cut_off();
        let before = sent.load(Ordering::SeqCst);
        assert!(before >= 1, "the cut-off overtook a send under way");
        let carrier = writer.join().unwrap();
        assert_eq!(sent.load(Ordering::SeqCst), before, "a datagram followed");
        drop(carrier);
    }

    /// A client that already holds another goodbye, which waits for the frames before it, still
    /// reports a revocation it reads. So does one that reads the goodbye, the end of those frames
    /// and the revocation at once.
    #[test]
    fn a_revocation_wins_over_a_goodbye_the_client_still_holds() {
        use crate::connection::carrier::{Carrier, CarrierError, Priority};
        for (cut, at_once) in [(false, false), (true, false), (false, true), (true, true)] {
            let fixture = Fixture::new();
            let (_listener, mut carrier, mut client) = carriers(&fixture);
            let goodbye = crate::protocol::frame::encode_core(
                &crate::protocol::CoreMessage::Goodbye(crate::protocol::Fatal::Stalled),
            )
            .unwrap()
            .frames
            .remove(0);
            carrier.offer(&goodbye, Priority::L0).unwrap();
            if at_once {
                // The ordinary drain, which ends L1 and L2.
                carrier.close();
            }
            carrier.flush().unwrap();
            let settle = Instant::now() + Duration::from_millis(100);
            while !at_once && Instant::now() < settle {
                assert!(
                    matches!(client.receive(), Ok(None)),
                    "the goodbye waits for L1 and L2"
                );
                client.flush().unwrap();
                crate::connection::io::wait_fd(client.readiness().read, false, settle);
            }
            if cut {
                carrier.sever().cut_off();
            }
            drop(carrier);
            if at_once {
                // All of it has arrived before the client reads.
                std::thread::sleep(Duration::from_millis(50));
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            let end = loop {
                match client.receive() {
                    Ok(None) => {}
                    end => break end,
                }
                let _ = client.flush();
                assert!(Instant::now() < deadline, "the connection never closed");
                let until = Instant::now() + Duration::from_millis(50);
                crate::connection::io::wait_fd(client.readiness().read, false, until);
            };
            if cut {
                assert_eq!(end.err(), Some(CarrierError::Revoked), "at once: {at_once}");
            } else {
                let goodbye = end.unwrap().unwrap();
                assert_eq!(goodbye.kind, crate::protocol::Kind::Goodbye as u8);
            }
        }
    }

    /// Revoking a pairing whose client reads nothing ends its connection at once, though the
    /// carrier still holds a reply the client never acknowledged. The client then reads the reason
    /// and nothing of the reply.
    #[test]
    fn revoking_a_client_that_reads_nothing_ends_its_connection_at_once() {
        use crate::connection::carrier::{Carrier, CarrierError};
        /// Answers every request with more than one flight of packets.
        struct Large(std::sync::mpsc::Sender<()>);
        impl PaneService for Large {
            fn admitted(&mut self, _: &Peer, _: ClientName, _: Outbox) {}
            fn request(&mut self, _: &Peer, _: RequestId, _: Operation) -> Dispatch {
                let _ = self.0.send(());
                Dispatch::reply(Ok(ReplyBody::Sessions(vec![[3; 32]; 48 * 1024])))
            }
            fn input(&mut self, _: &Peer, _: Input) {}
            fn view(&mut self, _: &Peer, _: View) {}
            fn effect_done(&mut self, _: &Peer, _: EffectDone) {}
            fn acknowledge(&mut self, _: &Peer, _: u64) {}
            fn disconnected(&mut self, _: &Peer) {}
            fn shutdown(&mut self) -> Result<(), CoreError> {
                Ok(())
            }
        }
        let fixture = Fixture::new();
        fixture.enable();
        let credential = DeviceCredential::generate().unwrap();
        let paired = fixture.enroll(&credential);
        let (asked, requests) = std::sync::mpsc::channel();
        let core = fixture.serve_next_with(service(Large(asked)));
        let mut carrier = admitted_carrier(&fixture.endpoint(), &paired, &credential);
        let request = crate::protocol::frame::encode_client(
            &crate::protocol::ClientMessage::Request(Box::new(crate::protocol::Request {
                id: RequestId(1),
                operation: nothing(),
            })),
        )
        .unwrap()
        .frames
        .remove(0);
        carrier
            .offer(&request, crate::connection::carrier::Priority::L0)
            .unwrap();
        carrier.flush().unwrap();
        requests.recv_timeout(Duration::from_secs(5)).unwrap();

        let revoked = Instant::now();
        fixture
            .management(Management::Revoke {
                operation: crypto::random().unwrap(),
                target: paired.pairing,
            })
            .unwrap();
        let _ = core.join().unwrap();
        assert!(
            revoked.elapsed() < crate::protocol::limits::STALL_AFTER / 2,
            "the connection waited for its client"
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        let ended = loop {
            match carrier.receive() {
                // The start of the reply may have left before the revocation, never all of it.
                Ok(Some(_)) => continue,
                Ok(None) => {}
                Err(error) => break error,
            }
            let _ = carrier.flush();
            assert!(Instant::now() < deadline, "the connection never closed");
            let readiness = carrier.readiness();
            let until = readiness.deadline.map_or(deadline, |at| at.min(deadline));
            crate::connection::io::wait_fd(readiness.read, false, until);
        };
        assert_eq!(ended, CarrierError::Revoked);
        // What a client that missed the reason learns when it comes back.
        let core = fixture.serve_next();
        assert!(matches!(
            DirectConnection::connect(&fixture.endpoint(), &paired, &credential),
            Err(DirectError::Revoked)
        ));
        let _ = core.join().unwrap();
    }

    /// A server that stopped receiving, as while it says goodbye, still takes the
    /// acknowledgements and credit that let its writes finish, and does not spin meanwhile.
    #[test]
    fn a_core_that_stopped_receiving_still_finishes_writing() {
        use crate::connection::carrier::{Carrier, Offer, Priority};
        use crate::protocol::Kind;
        let fixture = Fixture::new();
        let (listener, endpoint) = listener(&fixture.state);
        let pin = fixture.state.lock().unwrap().pin.clone();
        let frames = 4;
        let core = std::thread::spawn(move || {
            let mut stream = accept_from(&listener);
            stream.send(&"open").unwrap();
            let mut carrier = stream.into_carrier();
            let deadline = Instant::now() + Duration::from_secs(20);
            let (mut sent, mut turns) = (0, 0);
            let frame = raw(Kind::Frame, crate::protocol::limits::MAX_FRAME_BYTES, 9);
            // Never `receive`: only offer, flush and wait, as the I/O thread does once it
            // stopped reading.
            loop {
                turns += 1;
                if sent < frames && carrier.offer(&frame, Priority::L1).unwrap() == Offer::Accepted
                {
                    sent += 1;
                    continue;
                }
                let pending = carrier.flush().unwrap().pending;
                if sent == frames && !pending {
                    // Closing waits until the client acknowledged every stream to its end.
                    carrier.close();
                    if !carrier.flush().unwrap().pending {
                        break;
                    }
                }
                assert!(Instant::now() < deadline, "the writes never finished");
                let readiness = carrier.readiness();
                let until = readiness.deadline.map_or(deadline, |at| at.min(deadline));
                crate::connection::io::wait_fd(
                    readiness.progress.unwrap_or(readiness.read),
                    false,
                    until,
                );
            }
            turns
        });
        let credential = DeviceCredential::generate().unwrap();
        let mut stream = quic::dial_until(&endpoint, &pin, &credential, None).unwrap();
        assert_eq!(stream.receive::<String>().unwrap(), "open");
        let mut carrier = stream.into_carrier();
        let received = receive_frames(
            &mut carrier,
            frames,
            Instant::now() + Duration::from_secs(20),
        );
        assert_eq!(received.len(), frames);
        // Acknowledge the server's close until it is done.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !core.is_finished() && Instant::now() < deadline {
            let _ = carrier.receive();
            let _ = carrier.flush();
            let readiness = carrier.readiness();
            let until = readiness.deadline.map_or(deadline, |at| {
                at.min(Instant::now() + Duration::from_millis(50))
            });
            crate::connection::io::wait_fd(readiness.read, false, until);
        }
        let turns = core.join().unwrap();
        assert!(turns < 20_000, "the server spun for {turns} turns");
    }

    /// A level whose stream waits on flow control is full on its own; another level is still
    /// taken.
    #[test]
    fn a_blocked_bulk_stream_leaves_the_other_levels_open() {
        use crate::connection::carrier::{Carrier, Offer, Priority};
        use crate::protocol::Kind;
        let fixture = Fixture::new();
        let (listener, endpoint) = listener(&fixture.state);
        let pin = fixture.state.lock().unwrap().pin.clone();
        let core = std::thread::spawn(move || {
            let mut stream = accept_from(&listener);
            stream.send(&"open").unwrap();
            let mut carrier = stream.into_carrier();
            let bulk = raw(Kind::BulkReply, crate::protocol::limits::MAX_FRAME_BYTES, 2);
            let mut offers = Vec::new();
            for _ in 0..4 {
                offers.push(carrier.offer(&bulk, Priority::L2).unwrap());
                carrier.flush().unwrap();
            }
            let ping = crate::protocol::frame::encode_core(&crate::protocol::CoreMessage::Goodbye(
                crate::protocol::Fatal::Stopping,
            ))
            .unwrap()
            .frames
            .remove(0);
            let control = carrier.offer(&ping, Priority::L0).unwrap();
            // The connection stays open until the client is done.
            (offers, control, carrier)
        });
        let credential = DeviceCredential::generate().unwrap();
        let mut stream = quic::dial_until(&endpoint, &pin, &credential, None).unwrap();
        assert_eq!(stream.receive::<String>().unwrap(), "open");
        // The client never reads, so L2 runs out of credit.
        let (offers, control, carrier) = core.join().unwrap();
        assert!(offers.contains(&Offer::Full), "L2 must fill up: {offers:?}");
        assert_eq!(control, Offer::Accepted);
        drop(stream);
        drop(carrier);
    }

    /// The 33rd connection waiting for the host is refused at once.
    #[test]
    fn connections_past_the_pending_bound_are_refused() {
        let fixture = Fixture::new();
        let (listener, endpoint) = listener(&fixture.state);
        let pin = fixture.state.lock().unwrap().pin.clone();
        let waiting: Vec<_> = (0..32)
            .map(|_| {
                let (endpoint, pin) = (endpoint.clone(), pin.clone());
                std::thread::spawn(move || {
                    let credential = DeviceCredential::generate().unwrap();
                    let _ = quic::dial_until(&endpoint, &pin, &credential, None);
                })
            })
            .collect();
        let deadline = Instant::now() + Duration::from_secs(4);
        while listener.waiting() < 32 {
            assert!(
                Instant::now() < deadline,
                "only {} waited",
                listener.waiting()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let credential = DeviceCredential::generate().unwrap();
        let started = Instant::now();
        assert!(quic::dial_until(&endpoint, &pin, &credential, None).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(listener.waiting(), 32);
        drop(listener);
        for thread in waiting {
            thread.join().unwrap();
        }
    }

    /// A handshake that either side refuses is an authentication refusal, not a transport
    /// failure to retry.
    #[test]
    fn a_refused_tls_handshake_is_an_authentication_refusal() {
        let fixture = Fixture::new();
        let (listener, endpoint) = listener(&fixture.state);
        let pin = fixture.state.lock().unwrap().pin.clone();
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let certificate =
            rcgen::CertificateParams::new(vec![crate::connection::quic::MACHINE_NAME.into()])
                .unwrap()
                .self_signed(&pair)
                .unwrap()
                .der()
                .clone();
        let core = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(mut stream) = listener.accept() {
                    return stream.handshake(deadline).is_ok();
                }
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(pair.serialize_der().into());
        let seen = Arc::new(quic::Verification::default());
        let config = quic::presenting(&pin, certificate, key, Arc::clone(&seen)).unwrap();
        let address = Endpoint::from_url(&endpoint)
            .unwrap()
            .resolve(Instant::now() + Duration::from_secs(5))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let refused = QuicStream::connect(config, &address, deadline, &seen.verified);
        assert_eq!(
            refused.err().map(quic::transport),
            Some(DirectError::AuthenticationRefused)
        );
        assert!(!core.join().unwrap());
    }

    /// A UDP relay between clients and a server. Each client source gets its own upstream
    /// socket, so the server sees a new address when a client moves. `blackhole` drops a source's
    /// traffic both ways, as a network that vanished under a still-valid address. `losses` drops
    /// that many of the first datagrams from clients. `lose_close` drops the server's first
    /// datagram after a client's first Handshake packet: the close that refuses the client's
    /// certificate. `lose_next` drops the server's next datagram.
    struct Relay {
        address: std::net::SocketAddr,
        sources: Arc<Mutex<Vec<std::net::SocketAddr>>>,
        blackhole: Arc<Mutex<Option<std::net::SocketAddr>>>,
        losses: Arc<std::sync::atomic::AtomicUsize>,
        lose_close: Arc<std::sync::atomic::AtomicBool>,
        lose_next: Arc<std::sync::atomic::AtomicBool>,
        closes_lost: Arc<std::sync::atomic::AtomicUsize>,
        stop: Arc<std::sync::atomic::AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Relay {
        fn new(core: std::net::SocketAddr) -> Self {
            let front = UdpSocket::bind("127.0.0.1:0").unwrap();
            front.set_nonblocking(true).unwrap();
            let mut relay = Self {
                address: front.local_addr().unwrap(),
                sources: Arc::default(),
                blackhole: Arc::default(),
                losses: Arc::default(),
                lose_close: Arc::default(),
                lose_next: Arc::default(),
                closes_lost: Arc::default(),
                stop: Arc::default(),
                thread: None,
            };
            let running = Self {
                address: relay.address,
                sources: Arc::clone(&relay.sources),
                blackhole: Arc::clone(&relay.blackhole),
                losses: Arc::clone(&relay.losses),
                lose_close: Arc::clone(&relay.lose_close),
                lose_next: Arc::clone(&relay.lose_next),
                closes_lost: Arc::clone(&relay.closes_lost),
                stop: Arc::clone(&relay.stop),
                thread: None,
            };
            relay.thread = Some(std::thread::spawn(move || running.run(&front, core)));
            relay
        }

        fn run(&self, front: &UdpSocket, core: std::net::SocketAddr) {
            use std::sync::atomic::Ordering;
            let mut upstreams: Vec<(std::net::SocketAddr, UdpSocket)> = Vec::new();
            let mut buffer = [0; 65_536];
            // Set once a client sent its certificate, until the server's answer is dropped.
            let mut answer_lost = false;
            while !self.stop.load(Ordering::Acquire) {
                let mut idle = true;
                let dead = |source: &std::net::SocketAddr| {
                    *self.blackhole.lock().unwrap() == Some(*source)
                };
                while let Ok((count, source)) = front.recv_from(&mut buffer) {
                    idle = false;
                    if dead(&source)
                        || self
                            .losses
                            .try_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                                left.checked_sub(1)
                            })
                            .is_ok()
                    {
                        continue;
                    }
                    if self.lose_close.load(Ordering::Acquire)
                        && carries_handshake(&buffer[..count])
                    {
                        self.lose_close.store(false, Ordering::Release);
                        answer_lost = true;
                    }
                    if !upstreams.iter().any(|(known, _)| *known == source) {
                        let upstream = UdpSocket::bind((core.ip(), 0)).unwrap();
                        upstream.connect(core).unwrap();
                        upstream.set_nonblocking(true).unwrap();
                        upstreams.push((source, upstream));
                        self.sources.lock().unwrap().push(source);
                    }
                    let (_, upstream) = upstreams
                        .iter()
                        .find(|(known, _)| *known == source)
                        .unwrap();
                    let _ = upstream.send(&buffer[..count]);
                }
                for (source, upstream) in &upstreams {
                    while let Ok(count) = upstream.recv(&mut buffer) {
                        idle = false;
                        if answer_lost {
                            answer_lost = false;
                            self.closes_lost.fetch_add(1, Ordering::AcqRel);
                        } else if self.lose_next.swap(false, Ordering::AcqRel) {
                        } else if !dead(source) {
                            let _ = front.send_to(&buffer[..count], source);
                        }
                    }
                }
                if idle {
                    let mut sockets = vec![front];
                    sockets.extend(upstreams.iter().map(|(_, upstream)| upstream));
                    await_datagram(&sockets, Duration::from_millis(50));
                }
            }
        }
    }

    /// Waits until one of `sockets` has a datagram to read, or `limit` passes. A datagram wakes
    /// the relay at once. A relay that slept between reads added a timer delay to every packet,
    /// and macOS stretches short timers for a process under load, which made a handshake through
    /// the relay outlast the client's two seconds per address.
    fn await_datagram(sockets: &[&UdpSocket], limit: Duration) {
        use std::os::fd::AsRawFd;
        let mut descriptors = sockets
            .iter()
            .map(|socket| libc::pollfd {
                fd: socket.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect::<Vec<_>>();
        let milliseconds = libc::c_int::try_from(limit.as_millis()).unwrap_or(libc::c_int::MAX);
        // SAFETY: `descriptors` is a live array of that many pollfd entries, each naming a socket
        // that outlives the call. A failed or interrupted poll only ends the wait early.
        unsafe {
            libc::poll(
                descriptors.as_mut_ptr(),
                descriptors.len() as libc::nfds_t,
                milliseconds,
            );
        }
    }

    impl Drop for Relay {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Release);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    /// Whether a datagram holds a QUIC version 1 Handshake packet, alone or after an Initial.
    fn carries_handshake(datagram: &[u8]) -> bool {
        fn varint(bytes: &[u8]) -> Option<(usize, usize)> {
            let first = *bytes.first()?;
            let size = 1usize << (first >> 6);
            let value = bytes
                .get(1..size)?
                .iter()
                .fold(u64::from(first & 0x3f), |value, byte| {
                    value << 8 | u64::from(*byte)
                });
            Some((usize::try_from(value).ok()?, size))
        }
        fn walk(mut datagram: &[u8]) -> Option<bool> {
            while let Some(&first) = datagram.first() {
                // A short header packet is the last in its datagram.
                if first & 0x80 == 0 {
                    return Some(false);
                }
                let kind = (first >> 4) & 0x3;
                if kind == 2 {
                    return Some(true);
                }
                // Type and version, then each connection ID after its length.
                let mut at = 5;
                for _ in 0..2 {
                    at += 1 + usize::from(*datagram.get(at)?);
                }
                if kind == 0 {
                    let (token, size) = varint(datagram.get(at..)?)?;
                    at += size + token;
                }
                let (length, size) = varint(datagram.get(at..)?)?;
                datagram = datagram.get(at + size + length..)?;
            }
            Some(false)
        }
        walk(datagram).unwrap_or(false)
    }

    /// A client sends a lost Initial packet again before it tries the next address, so one lost
    /// packet never moves it off a server that answers.
    #[test]
    fn a_lost_initial_is_sent_again_before_the_next_address() {
        let fixture = Fixture::new();
        let (listener, endpoint) = listener(&fixture.state);
        let pin = fixture.state.lock().unwrap().pin.clone();
        let core_address = Endpoint::from_url(&endpoint)
            .unwrap()
            .resolve(Instant::now() + Duration::from_secs(5))
            .unwrap()[0];
        let relay = Relay::new(core_address);
        relay.losses.store(1, std::sync::atomic::Ordering::Release);
        // Nothing answers at the next address.
        let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
        let core = std::thread::spawn(move || {
            let mut stream = accept_from(&listener);
            stream.send(&"open").unwrap();
            stream
        });
        let credential = DeviceCredential::generate().unwrap();
        let seen = Arc::new(quic::Verification::default());
        let config = quic::presenting(
            &pin,
            quic::tests_certificate(credential.expose_bytes()).into(),
            rustls::pki_types::PrivateKeyDer::Pkcs8(credential.expose_bytes().to_vec().into()),
            Arc::clone(&seen),
        )
        .unwrap();
        let mut stream = QuicStream::connect(
            config,
            &[relay.address, silent.local_addr().unwrap()],
            Instant::now() + Duration::from_secs(5),
            &seen.verified,
        )
        .unwrap();
        assert_eq!(stream.receive::<String>().unwrap(), "open");
        drop(core.join().unwrap());
    }

    /// The path under a client dies while its address stays valid. The client's unanswered ping
    /// makes it move to a new socket; the server validates the new path, and the session goes on
    /// with no second admission and no end, so the client keeps its Pane control.
    #[test]
    fn an_unanswered_ping_moves_the_client_to_a_new_path_and_keeps_its_session() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Session {
            admitted: Arc<AtomicUsize>,
            ended: Arc<AtomicUsize>,
        }
        impl PaneService for Session {
            fn admitted(&mut self, _: &Peer, _: ClientName, _: Outbox) {
                self.admitted.fetch_add(1, Ordering::SeqCst);
            }
            fn request(&mut self, _: &Peer, _: RequestId, _: Operation) -> Dispatch {
                Dispatch::reply(Err(Refusal::Unsupported))
            }
            fn input(&mut self, _: &Peer, _: Input) {}
            fn view(&mut self, _: &Peer, _: View) {}
            fn effect_done(&mut self, _: &Peer, _: EffectDone) {}
            fn acknowledge(&mut self, _: &Peer, _: u64) {}
            fn disconnected(&mut self, _: &Peer) {
                self.ended.fetch_add(1, Ordering::SeqCst);
            }
            fn shutdown(&mut self) -> Result<(), CoreError> {
                Ok(())
            }
        }
        let fixture = Fixture::new();
        fixture.enable();
        let credential = DeviceCredential::generate().unwrap();
        let paired = fixture.enroll(&credential);
        let core_address = Endpoint::from_url(&fixture.endpoint())
            .unwrap()
            .resolve(Instant::now() + Duration::from_secs(5))
            .unwrap()[0];
        let relay = Relay::new(core_address);
        let (admitted, ended) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let core = fixture.serve_next_with(service(Session {
            admitted: Arc::clone(&admitted),
            ended: Arc::clone(&ended),
        }));
        let link = connect(&format!("quic://{}", relay.address), &paired, &credential);
        // Enough round trips that the path's round-trip estimate reflects the path rather than a
        // handshake slowed by other tests, so recovery after the move is not held up by an
        // inflated probe timeout.
        for _ in 0..50 {
            assert!(matches!(
                request(&link, nothing()),
                Err(RequestError::Refused(Refusal::Unsupported))
            ));
        }
        let first = relay.sources.lock().unwrap()[0];
        *relay.blackhole.lock().unwrap() = Some(first);
        // The link pings after 5 s of silence and suspects its path 2.5 s later.
        let deadline = Instant::now() + crate::protocol::limits::DEAD_AFTER;
        while relay.sources.lock().unwrap().len() < 2 {
            assert!(Instant::now() < deadline, "the client never moved");
            std::thread::sleep(Duration::from_millis(20));
        }
        let reply = request(&link, nothing());
        assert!(
            matches!(reply, Err(RequestError::Refused(Refusal::Unsupported))),
            "{reply:?}"
        );
        assert_eq!(link.health(), crate::connection::link::Health::Live);
        assert_eq!(admitted.load(Ordering::SeqCst), 1, "no second admission");
        assert_eq!(ended.load(Ordering::SeqCst), 0, "the session never ended");
        drop(link);
        let _ = core.join().unwrap();
    }

    /// A refusal's close is lost on the way. The server keeps the closed connection draining and
    /// sends the close again when the client's next packet arrives, so the client still reports a
    /// refusal rather than a transport failure to retry.
    #[test]
    fn a_refusal_whose_close_is_lost_is_still_a_refusal() {
        use std::sync::atomic::Ordering;
        let fixture = Fixture::new();
        let (listener, endpoint) = listener(&fixture.state);
        let pin = fixture.state.lock().unwrap().pin.clone();
        let core_address = Endpoint::from_url(&endpoint)
            .unwrap()
            .resolve(Instant::now() + Duration::from_secs(5))
            .unwrap()[0];
        let relay = Relay::new(core_address);
        relay.lose_close.store(true, Ordering::Release);
        // An ECDSA certificate, which the server refuses in the handshake.
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let certificate =
            rcgen::CertificateParams::new(vec![crate::connection::quic::MACHINE_NAME.into()])
                .unwrap()
                .self_signed(&pair)
                .unwrap()
                .der()
                .clone();
        // The listener outlives the refused connection, which drains on its thread.
        let core = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(mut stream) = listener.accept() {
                    let refused = stream.handshake(deadline).is_err();
                    return (refused, listener);
                }
                assert!(Instant::now() < deadline, "QUIC accept deadline");
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(pair.serialize_der().into());
        let seen = Arc::new(quic::Verification::default());
        let config = quic::presenting(&pin, certificate, key, Arc::clone(&seen)).unwrap();
        let refused = QuicStream::connect(
            config,
            &[relay.address],
            Instant::now() + Duration::from_secs(5),
            &seen.verified,
        );
        assert_eq!(
            relay.closes_lost.load(Ordering::Acquire),
            1,
            "the close was lost"
        );
        assert_eq!(
            refused.err().map(quic::transport),
            Some(DirectError::AuthenticationRefused)
        );
        let (core_refused, listener) = core.join().unwrap();
        assert!(core_refused);
        drop(listener);
    }

    fn listener_state(fixture: &Fixture) -> ListenerState {
        let ManagementReply::Status(status) = fixture.management(Management::Status).unwrap()
        else {
            panic!()
        };
        status.listener
    }

    /// Moving Network Access from the wildcard to one address of the same port binds at once when
    /// no connection holds the old socket.
    #[test]
    fn changing_the_address_without_connections_binds_at_once() {
        let fixture = Fixture::new();
        let wildcard = fixture.listen_at(std::net::Ipv4Addr::UNSPECIFIED.into());
        let specific =
            std::net::SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), wildcard.port());
        fixture
            .management(Management::SetPolicy {
                enabled: true,
                policy: Some(NetworkPolicy::new(specific).unwrap()),
            })
            .unwrap();
        assert_eq!(
            listener_state(&fixture),
            ListenerState::Listening { addr: specific }
        );
    }

    /// While a connection of the old address still holds its socket, the new address waits as
    /// `Starting`, then binds once that connection ended with its goodbye. Narrowing from every
    /// interface to one address of the same port is such a move.
    #[test]
    fn changing_the_address_with_a_live_connection_binds_once_it_ends() {
        let fixture = Fixture::new();
        let wildcard = fixture.listen_at(std::net::Ipv4Addr::UNSPECIFIED.into());
        let specific =
            std::net::SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), wildcard.port());
        let credential = DeviceCredential::generate().unwrap();
        let paired = fixture.enroll(&credential);
        let core = fixture.serve_next();
        let link = connect(&format!("quic://{specific}"), &paired, &credential);
        assert!(matches!(
            request(&link, nothing()),
            Err(RequestError::Refused(Refusal::Unsupported))
        ));
        fixture
            .management(Management::SetPolicy {
                enabled: true,
                policy: Some(NetworkPolicy::new(specific).unwrap()),
            })
            .unwrap();
        assert!(matches!(
            listener_state(&fixture),
            ListenerState::Starting { .. } | ListenerState::Listening { .. }
        ));
        assert_eq!(
            ended(&link),
            LinkError::Goodbye(crate::protocol::Fatal::Revoked)
        );
        drop(link);
        let _ = core.join().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while listener_state(&fixture) != (ListenerState::Listening { addr: specific }) {
            assert!(
                Instant::now() < deadline,
                "still {:?}",
                listener_state(&fixture)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let core = fixture.serve_next();
        let link = connect(&format!("quic://{specific}"), &paired, &credential);
        assert!(matches!(
            request(&link, nothing()),
            Err(RequestError::Refused(Refusal::Unsupported))
        ));
        drop(link);
        let _ = core.join().unwrap();
    }

    /// The address the system would send from to reach the internet, when it has a route.
    fn routed_ipv4() -> Option<std::net::IpAddr> {
        let socket = UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)).ok()?;
        socket
            .connect((std::net::Ipv4Addr::new(192, 0, 2, 1), 9))
            .ok()?;
        Some(socket.local_addr().ok()?.ip()).filter(|ip| !ip.is_loopback())
    }

    /// Widening Network Access from one address to every interface at the same port keeps the paired
    /// connection of that address and its invitations. Clients of the
    /// server's other addresses then connect too, each answered from the address it dialed.
    #[test]
    fn widening_to_every_interface_keeps_paired_connections_and_answers_every_address() {
        let fixture = Fixture::new();
        let specific = fixture.listen_at(std::net::Ipv4Addr::LOCALHOST.into());
        let credential = DeviceCredential::generate().unwrap();
        let paired = fixture.enroll(&credential);
        let core = fixture.serve_next();
        let kept = connect(&format!("quic://{specific}"), &paired, &credential);
        assert!(matches!(
            request(&kept, nothing()),
            Err(RequestError::Refused(Refusal::Unsupported))
        ));
        let pending = fixture.invite();
        let wildcard = NetworkPolicy::every_interface(specific.port()).unwrap();
        fixture
            .management(Management::SetPolicy {
                enabled: true,
                policy: Some(wildcard.clone()),
            })
            .unwrap();
        assert_eq!(
            listener_state(&fixture),
            ListenerState::Listening {
                addr: wildcard.bind
            }
        );
        assert!(matches!(
            request(&kept, nothing()),
            Err(RequestError::Refused(Refusal::Unsupported))
        ));
        assert_eq!(kept.health(), crate::connection::link::Health::Live);
        // The invitation issued before the change still admits a claim.
        fixture.claim(&pending, &DeviceCredential::generate().unwrap());
        let mut addresses = vec![
            std::net::SocketAddr::new(std::net::Ipv6Addr::LOCALHOST.into(), specific.port()),
            specific,
        ];
        if let Some(routed) = routed_ipv4() {
            addresses.push(std::net::SocketAddr::new(routed, specific.port()));
        }
        for address in addresses {
            let core = fixture.serve_next();
            let link = connect(&format!("quic://{address}"), &paired, &credential);
            assert!(
                matches!(
                    request(&link, nothing()),
                    Err(RequestError::Refused(Refusal::Unsupported))
                ),
                "{address}"
            );
            drop(link);
            let _ = core.join().unwrap();
        }
        assert_eq!(kept.health(), crate::connection::link::Health::Live);
        drop(kept);
        let _ = core.join().unwrap();
    }

    /// Another QUIC service on an address, one with another ALPN, refuses the protocol before
    /// the pinned server could be verified. That is an incompatibility, not a refused proof,
    /// and the client goes on to the next address.
    #[test]
    fn another_quic_service_is_incompatible_and_the_next_address_still_connects() {
        let fixture = Fixture::new();
        fixture.enable();
        let credential = DeviceCredential::generate().unwrap();
        let paired = fixture.enroll(&credential);
        // A QUIC service with this server's certificate and another protocol.
        let other = {
            let state = fixture.state.lock().unwrap();
            let (certificate, key) = state.certificate();
            let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.to_vec().into()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(key.to_vec().into()),
            )
            .unwrap();
            tls.alpn_protocols = vec![b"other/1".to_vec()];
            let config = crate::connection::quic::server_config(tls).unwrap();
            loopback_listener(config)
        };
        let other_address = other.address();
        let elsewhere = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Some(mut stream) = other.accept() {
                    let _ = stream.handshake(deadline);
                    return;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        let alone =
            DirectConnection::connect(&format!("quic://{other_address}"), &paired, &credential);
        assert_eq!(alone.err(), Some(DirectError::IncompatibleProtocol));
        elsewhere.join().unwrap();

        let real = Endpoint::from_url(&fixture.endpoint())
            .unwrap()
            .resolve(Instant::now() + Duration::from_secs(5))
            .unwrap()[0];
        let core = fixture.serve_next();
        let seen = Arc::new(quic::Verification::default());
        let config = quic::presenting(
            &paired.pin,
            quic::tests_certificate(credential.expose_bytes()).into(),
            rustls::pki_types::PrivateKeyDer::Pkcs8(credential.expose_bytes().to_vec().into()),
            Arc::clone(&seen),
        )
        .unwrap();
        // The first address speaks another protocol; the second is the server.
        let stream = QuicStream::connect(
            config,
            &[other_address, real],
            Instant::now() + Duration::from_secs(5),
            &seen.verified,
        );
        assert!(stream.is_ok());
        drop(stream);
        let _ = core.join();
    }

    /// Measures a paired request's round trip over QUIC on loopback. Run it with
    /// `mise run bench:latency:quic`.
    #[test]
    #[ignore = "a measurement; run with `mise run bench:latency:quic`"]
    fn quic_request_round_trip_on_loopback() {
        const ROUNDS: usize = 2000;
        let fixture = Fixture::new();
        fixture.enable();
        let credential = DeviceCredential::generate().unwrap();
        let paired = fixture.enroll(&credential);
        let core = fixture.serve_next_with(service(Refusing));
        let link = connect_quic(&fixture.endpoint(), &paired, &credential);
        let operation = nothing;
        for _ in 0..200 {
            let _ = request(&link, operation());
        }
        let mut samples: Vec<Duration> = (0..ROUNDS)
            .map(|_| {
                let started = Instant::now();
                assert!(matches!(
                    request(&link, operation()),
                    Err(RequestError::Refused(Refusal::Unsupported))
                ));
                started.elapsed()
            })
            .collect();
        samples.sort();
        let percentile = |p: usize| samples[(ROUNDS * p / 100).min(ROUNDS - 1)];
        println!(
            "QUIC request round trip on loopback over {ROUNDS} requests: p50 {:?}, p95 {:?}, p99 {:?}, max {:?}",
            percentile(50),
            percentile(95),
            percentile(99),
            samples[ROUNDS - 1]
        );
        drop(link);
        let _ = core.join().unwrap();
    }

    mod transfers;
}

#[test]
fn claim_polling_is_scoped_to_the_exact_invitation() {
    let fixture = Fixture::new();
    fixture.enable();
    let first = fixture.invite();
    let second = fixture.invite();
    let credential = DeviceCredential::generate().unwrap();
    let first_claim = fixture.claim(&first, &credential);
    let second_claim = fixture.claim(&second, &credential);
    let ManagementReply::Claims(claims) = fixture
        .management(Management::Claims {
            invitation: Some(first.id()),
        })
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(claims, vec![first_claim]);
    let ManagementReply::Claims(claims) = fixture
        .management(Management::Claims {
            invitation: Some(second.id()),
        })
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(claims, vec![second_claim]);
    let ManagementReply::Claims(claims) = fixture
        .management(Management::Claims {
            invitation: Some([0; 32]),
        })
        .unwrap()
    else {
        panic!()
    };
    assert!(claims.is_empty());
}

#[test]
fn cancellation_receipts_are_bound_to_the_original_claim_and_created_pairing() {
    let fixture = Fixture::new();
    fixture.enable();
    let invitation = fixture.invite();
    let credential = DeviceCredential::generate().unwrap();
    let claim = fixture.claim(&invitation, &credential);
    fixture
        .management(Management::Approve(claim.clone()))
        .unwrap();
    let mut enrollment = Enrollment::resume(
        invitation.endpoint(),
        invitation.machine_pin().clone(),
        claim.id,
        &credential,
    )
    .unwrap();
    let core = fixture.serve_next();
    let receipt = enrollment.cancel().unwrap().unwrap();
    core.join().unwrap().unwrap();
    assert_eq!(enrollment.validate_cancellation(&receipt), Ok(()));
    let mut changed = receipt;
    changed.operation = [0; 32];
    assert_eq!(
        enrollment.validate_cancellation(&changed),
        Err(DirectError::Substituted)
    );
}

#[test]
fn an_expired_client_deadline_sends_no_authentication() {
    let credential = DeviceCredential::generate().unwrap();
    let pin = MachinePin {
        build: "spaceterm-development".into(),
        core: [1; 32],
        public_key: [2; 32],
        certificate: [3; 32],
    };
    let paired = PairedDevice {
        pin,
        pairing: [4; 32],
        client: [5; 32],
    };
    let started = std::time::Instant::now();
    assert!(matches!(
        DirectConnection::connect_until("quic://127.0.0.1:9", &paired, &credential, started),
        Err(DirectError::Transport)
    ));
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
}

#[test]
fn authentication_accepts_signed_work_majors_for_service_admission() {
    struct Exchange {
        frames: std::collections::VecDeque<serde_json::Value>,
        sent: usize,
    }
    impl client::Messages for Exchange {
        fn send(&mut self, _: &impl serde::Serialize) -> Result<(), DirectError> {
            self.sent += 1;
            Ok(())
        }
        fn receive<T: serde::de::DeserializeOwned>(&mut self) -> Result<T, DirectError> {
            serde_json::from_value(self.frames.pop_front().unwrap())
                .map_err(|_| DirectError::InvalidRequest)
        }
    }
    let core = DeviceCredential::generate().unwrap();
    let credential = DeviceCredential::generate().unwrap();
    let pin = MachinePin {
        core: [1; 32],
        public_key: crypto::public(core.expose_bytes()).unwrap(),
        certificate: [2; 32],
        build: "Development".into(),
    };
    for (major, tampered, expected) in [
        (crate::protocol::MAJOR, false, None),
        (crate::protocol::MAJOR + 1, false, None),
        (
            crate::protocol::MAJOR + 1,
            true,
            Some(DirectError::AuthenticationRefused),
        ),
    ] {
        let mut challenge = wire::Challenge {
            major,
            pin: pin.clone(),
            nonce: [3; 32],
            generation: [4; 32],
            machine_name: "Test".into(),
            proof: Vec::new(),
        };
        challenge.proof = crypto::sign(
            core.expose_bytes(),
            &wire::transcript(
                "server",
                &pin,
                &challenge.nonce,
                &(major, &challenge.machine_name, &challenge.generation),
            )
            .unwrap(),
        )
        .unwrap();
        if tampered {
            challenge.major += 1;
        }
        let mut exchange = Exchange {
            frames: [
                serde_json::to_value(challenge).unwrap(),
                serde_json::to_value(Ok::<_, DirectError>(wire::Answer::Enrollment(None))).unwrap(),
            ]
            .into(),
            sent: 0,
        };
        let result = client::exchange_on(
            &mut exchange,
            &pin,
            &credential,
            wire::Action::Finish {
                claim: [5; 32],
                key: crypto::public(credential.expose_bytes()).unwrap(),
            },
            None,
            None,
        );
        assert_eq!(result.err(), expected);
        assert_eq!(exchange.sent, usize::from(expected.is_none()));
    }
}
