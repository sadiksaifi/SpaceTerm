//! Transfers over a paired connection: file bytes on QUIC data streams beside the work frames.
use super::*;
use crate::connection::carrier::Carrier;
use crate::protocol::version::{ProtocolVersion, WORK};
use crate::protocol::{Fatal, Kind, Lane};
use spaceterm_client::connection::data::{
    DataStreams, DataWrite, MAX_DATA_STREAMS, read_item_header, write_item_header,
};
use spaceterm_client::work::AdmittedWork;
use spaceterm_protocol::transfer::{
    self, Destination, Entry, EntryKind, EntryPath, EntryStatus, Hash, MachinePath, Mtime, Owner,
    Plan, SourceKind, StreamHeader,
};
use std::io::{Read, Write};

/// A paired client's work link, started as the client starts it: with the version its
/// admission selected.
fn work_link(endpoint: &str, paired: &PairedDevice, credential: &DeviceCredential) -> CoreLink {
    let connection = DirectConnection::connect(endpoint, paired, credential).unwrap();
    let (carrier, negotiated) = connection.admit((&paired.client, &"Test".into())).unwrap();
    assert_eq!(negotiated.selected, WORK);
    AdmittedWork {
        carrier,
        selected: negotiated.selected,
    }
    .start(Arc::new(|_| {}))
    .unwrap()
}

fn ask(link: &CoreLink, request: transfer::Request) -> Result<transfer::Reply, transfer::Error> {
    match super::request(link, Operation::Transfer(request)) {
        Ok(ReplyBody::Transfer(reply)) => reply,
        other => panic!("unexpected reply {other:?} health {:?}", link.health()),
    }
}

fn content(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| seed.wrapping_add((index % 251) as u8))
        .collect()
}

fn file(name: &str, bytes: &[u8]) -> Entry {
    Entry {
        path: EntryPath(name.as_bytes().to_vec()),
        kind: EntryKind::File {
            size: bytes.len() as u64,
            hash: Hash::from_blake3(blake3::hash(bytes).as_bytes()),
            mode: 0o600,
            mtime: Mtime {
                seconds: 1_700_000_000,
                nanos: 0,
            },
        },
    }
}

/// Opens an upload of one file into the client's Upload Staging and returns its transfer and
/// the header of its data stream.
fn open_upload(link: &CoreLink, name: &str, bytes: &[u8]) -> (transfer::TransferId, StreamHeader) {
    let upload = transfer::Upload {
        destination: Destination::Staging {
            owner: Owner::Client,
        },
        entries: vec![file(name, bytes)],
        more: false,
    };
    let Ok(transfer::Reply::Planned { transfer, plans }) =
        ask(link, transfer::Request::Upload(upload))
    else {
        panic!("the upload opened");
    };
    let Plan::Need { offset, stream } = plans[0].plan else {
        panic!("the file needs its bytes");
    };
    (transfer, StreamHeader { stream, offset })
}

fn local(path: &MachinePath) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStrExt;
    std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&path.0))
}

struct Paired {
    fixture: Fixture,
    link: CoreLink,
    core: std::thread::JoinHandle<Result<(), CoreError>>,
}

/// A paired client connected to a Core that runs Transfers.
fn paired() -> Paired {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);
    let core = fixture.serve_next_with_transfers();
    let link = work_link(&fixture.endpoint(), &paired, &credential);
    Paired {
        fixture,
        link,
        core,
    }
}

impl Paired {
    fn end(self) {
        drop(self.link);
        let _ = self.core.join().unwrap();
        drop(self.fixture);
    }
}

#[test]
fn an_upload_travels_on_a_data_stream_and_its_commit_waits_for_the_bytes() {
    let paired = paired();
    let bytes = content(1, 3_000_000);
    let (transfer, header) = open_upload(&paired.link, "big.bin", &bytes);
    let data = paired.link.data().expect("a paired link has data streams");
    let mut stream = data.open().unwrap();
    write_item_header(Kind::UploadStream, &header, &mut stream).unwrap();
    stream.write_all(&bytes).unwrap();
    stream.finish().unwrap();
    // The commit travels ahead of the file's last bytes, and still finds them all.
    let Ok(transfer::Reply::Committed(committed)) =
        ask(&paired.link, transfer::Request::Commit { transfer })
    else {
        panic!("the commit was answered");
    };
    assert_eq!(committed.statuses, [EntryStatus::Placed]);
    let placed = local(&committed.roots[0].path);
    assert!(placed.starts_with(paired.fixture.paths.uploads()));
    assert_eq!(std::fs::read(placed).unwrap(), bytes);
    paired.end();
}

#[test]
fn a_download_arrives_on_a_stream_the_core_opens() {
    let paired = paired();
    let source = paired.fixture.paths.state.join("source.bin");
    let bytes = content(2, 2_500_000);
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, &bytes).unwrap();
    use std::os::unix::ffi::OsStrExt;
    let download = transfer::Download {
        paths: vec![MachinePath(source.as_os_str().as_bytes().to_vec())],
        recurse: false,
    };
    let Ok(transfer::Reply::Manifest { transfer, entries }) =
        ask(&paired.link, transfer::Request::Download(download))
    else {
        panic!("the download opened");
    };
    let SourceKind::File { stream, size, .. } = entries[0].kind else {
        panic!("a file");
    };
    assert_eq!(size, bytes.len() as u64);

    let offset = 1_000_000;
    let pulled = paired
        .link
        .request(Operation::Transfer(transfer::Request::Pull {
            transfer,
            entry: 0,
            offset,
        }))
        .unwrap();
    let data = paired.link.data().unwrap();
    let mut incoming = data
        .accept(Instant::now() + Duration::from_secs(10))
        .expect("the Core opened a data stream");
    assert_eq!(
        read_item_header(Kind::DownloadStream, &mut incoming).unwrap(),
        Some(StreamHeader { stream, offset })
    );
    let mut received = Vec::new();
    incoming.read_to_end(&mut received).unwrap();
    assert_eq!(received, bytes[offset as usize..]);
    let ReplyBody::Transfer(pulled) = pulled.wait().unwrap() else {
        panic!("a transfer reply");
    };
    assert_eq!(
        pulled,
        Ok(transfer::Reply::Pulled {
            hash: Hash::from_blake3(blake3::hash(&bytes).as_bytes())
        })
    );
    assert_eq!(
        ask(&paired.link, transfer::Request::Cancel { transfer }),
        Ok(transfer::Reply::Cancelled)
    );
    paired.end();
}

/// Another writer of the same file, a stream past a limit or a plan that was replaced makes
/// the Core stop an upload stream. Each stopped stream must give its place back, or a client
/// that keeps trying runs out of the streams the Core allows and waits forever.
#[test]
fn an_upload_stream_the_core_stops_gives_its_place_back() {
    let paired = paired();
    let data = paired.link.data().expect("a paired link has data streams");
    let (done, finished) = std::sync::mpsc::channel();
    let stopped = {
        let data = data.clone();
        std::thread::spawn(move || {
            for round in 0..3 * MAX_DATA_STREAMS {
                let mut stream = data.open().expect("room for one stream");
                // The Core knows no plan for this token and stops the stream.
                let unknown = StreamHeader {
                    stream: transfer::StreamToken([round as u8 + 1; 16]),
                    offset: 0,
                };
                write_item_header(Kind::UploadStream, &unknown, &mut stream).unwrap();
                let chunk = vec![0; 64 * 1024];
                while stream.write_all(&chunk).is_ok() {}
            }
            let _ = done.send(());
        })
    };
    finished
        .recv_timeout(Duration::from_secs(30))
        .expect("every stopped stream ended instead of waiting for a place");
    stopped.join().unwrap();

    // And a stream the Core wants still gets through.
    let bytes = content(7, 400_000);
    let (transfer, header) = open_upload(&paired.link, "after.bin", &bytes);
    let mut stream = data.open().unwrap();
    write_item_header(Kind::UploadStream, &header, &mut stream).unwrap();
    stream.write_all(&bytes).unwrap();
    stream.finish().unwrap();
    let Ok(transfer::Reply::Committed(committed)) =
        ask(&paired.link, transfer::Request::Commit { transfer })
    else {
        panic!("the commit was answered");
    };
    assert_eq!(committed.statuses, [EntryStatus::Placed]);
    paired.end();
}

/// Terminal input and requests travel on L0, ahead of file bytes. While a large upload runs,
/// a request still makes its round trip at once instead of waiting for the upload.
#[test]
fn a_request_round_trip_stays_fast_during_a_large_upload() {
    let paired = paired();
    let bytes = content(3, 64 * 1024 * 1024);
    let (transfer, header) = open_upload(&paired.link, "large.bin", &bytes);
    let data = paired.link.data().unwrap();
    let uploading = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let upload = {
        let uploading = Arc::clone(&uploading);
        std::thread::spawn(move || {
            let mut stream = data.open().unwrap();
            write_item_header(Kind::UploadStream, &header, &mut stream).unwrap();
            stream.write_all(&bytes).unwrap();
            let finished = stream.finish();
            uploading.store(false, std::sync::atomic::Ordering::Release);
            finished
        })
    };
    let mut during = Vec::new();
    while uploading.load(std::sync::atomic::Ordering::Acquire) {
        let started = Instant::now();
        assert_eq!(
            ask(&paired.link, transfer::Request::Capabilities).map(|_| ()),
            Ok(())
        );
        during.push(started.elapsed());
    }
    upload.join().unwrap().unwrap();
    during.sort();
    // Many round trips fit into the upload, and a typical one takes far less than a blink.
    // A request that waited behind file bytes would take as long as the upload itself.
    assert!(during.len() >= 20, "{} round trips", during.len());
    let median = during[during.len() / 2];
    assert!(median < Duration::from_millis(200), "median {median:?}");
    let Ok(transfer::Reply::Committed(committed)) =
        ask(&paired.link, transfer::Request::Commit { transfer })
    else {
        panic!("the commit was answered");
    };
    assert_eq!(committed.statuses, [EntryStatus::Placed]);
    paired.end();
}

/// An admitted client carrier that offered `versions`, before its link starts.
fn admitted_at(
    fixture: &Fixture,
    paired: &PairedDevice,
    credential: &DeviceCredential,
    versions: &[ProtocolVersion],
) -> crate::connection::quic::QuicCarrier {
    let mut stream = quic::dial_until(&fixture.endpoint(), &paired.pin, credential, None).unwrap();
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
    let negotiated = crate::protocol::admit_lane(
        &mut stream,
        (&paired.client, &"Test".into()).into(),
        &paired.pin.core,
        &paired.pin.build,
        (Lane::Work, versions),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(Some(&negotiated.selected), versions.first());
    stream.into_carrier()
}

/// Drives `carrier` for `time`, as its I/O thread would, and returns the frames it received
/// and whether the connection ended.
fn drive(
    carrier: &mut crate::connection::quic::QuicCarrier,
    time: Duration,
) -> (Vec<crate::protocol::RawFrame>, bool) {
    let deadline = Instant::now() + time;
    let mut frames = Vec::new();
    loop {
        match carrier.receive() {
            Ok(Some(frame)) => {
                frames.push(frame);
                continue;
            }
            Ok(None) => {}
            Err(_) => return (frames, true),
        }
        if carrier.flush().is_err() {
            return (frames, true);
        }
        if Instant::now() >= deadline {
            return (frames, false);
        }
        let readiness = carrier.readiness();
        let until = readiness.deadline.map_or(deadline, |at| at.min(deadline));
        crate::connection::io::wait_fd(readiness.read, false, until);
    }
}

/// How many data streams the Core lets `carrier` open.
fn open_all(carrier: &mut crate::connection::quic::QuicCarrier) -> usize {
    let mut opened = 0;
    for _ in 0..20 {
        drive(carrier, Duration::from_millis(50));
        while carrier.open().is_some() {
            opened += 1;
        }
    }
    opened
}

#[test]
fn only_a_connection_with_transfers_gets_credit_for_data_streams() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);

    // Work 3.2: the two level streams and the data streams.
    let core = fixture.serve_next_with_transfers();
    let mut carrier = admitted_at(&fixture, &paired, &credential, &[WORK]);
    carrier.enable(MAX_DATA_STREAMS);
    assert_eq!(open_all(&mut carrier), 2 + MAX_DATA_STREAMS);
    drop(carrier);
    let _ = core.join().unwrap();

    // Work 3.1: what a connection always had, and no more.
    let core = fixture.serve_next_with_transfers();
    let before = ProtocolVersion { major: 3, minor: 1 };
    let mut carrier = admitted_at(&fixture, &paired, &credential, &[before]);
    carrier.enable(MAX_DATA_STREAMS);
    assert_eq!(open_all(&mut carrier), 2);
    drop(carrier);
    let _ = core.join().unwrap();
}

#[test]
fn a_data_stream_on_a_connection_without_transfers_is_a_violation() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);
    let core = fixture.serve_next_with_transfers();
    let before = ProtocolVersion { major: 3, minor: 1 };
    let mut carrier = admitted_at(&fixture, &paired, &credential, &[before]);
    // A client that has data streams of its own opens one all the same.
    carrier.enable(MAX_DATA_STREAMS);
    let stream = carrier.open().unwrap();
    assert_eq!(carrier.write(stream, b""), DataWrite::Wrote(0));
    assert_eq!(carrier.write(stream, b"file bytes"), DataWrite::Wrote(10));
    let (frames, _) = drive(&mut carrier, Duration::from_secs(5));
    let goodbye = frames
        .into_iter()
        .find(|frame| frame.kind == Kind::Goodbye as u8)
        .expect("the Core said goodbye");
    let mut assembler = crate::protocol::frame::Assembler::default();
    assert!(matches!(
        assembler.core(goodbye),
        Ok(Some(crate::protocol::CoreMessage::Goodbye(
            Fatal::ProtocolViolation
        )))
    ));
    drop(carrier);
    let _ = core.join().unwrap();
}

/// A client of work 3.1 asks for nothing new, and a Core of work 3.2 serves it as before.
#[test]
fn a_work_3_1_client_is_served_without_transfers() {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);
    let core = fixture.serve_next_with_transfers();
    let before = ProtocolVersion { major: 3, minor: 1 };
    let carrier = admitted_at(&fixture, &paired, &credential, &[before]);
    let link = AdmittedWork {
        carrier: Box::new(carrier),
        selected: before,
    }
    .start(Arc::new(|_| {}))
    .unwrap();
    assert!(link.data().is_none());
    // The client never sends what its connection lacks.
    assert!(matches!(
        link.request(Operation::Transfer(transfer::Request::Capabilities)),
        Err(LinkError::Unsupported)
    ));
    assert!(matches!(
        request(&link, nothing()),
        Err(RequestError::Refused(Refusal::Unsupported))
    ));
    drop(link);
    let _ = core.join().unwrap();
}

/// A client's `Transfers` over a real pairing: the engine, the work link and its QUIC data
/// streams against a Core that runs Transfers.
struct Machine {
    fixture: Fixture,
    machine: spaceterm_client::PairedMachine,
    scratch: std::path::PathBuf,
    core: std::thread::JoinHandle<Result<(), CoreError>>,
}

struct Dial {
    endpoint: String,
    paired: PairedDevice,
    credential: DeviceCredential,
}

impl DirectConnector for Dial {
    fn connect(&self) -> Result<DirectConnection, DirectError> {
        DirectConnection::connect(&self.endpoint, &self.paired, &self.credential)
    }

    fn connect_with(
        &self,
        _wait: &spaceterm_client::WaitLimit,
    ) -> Result<DirectConnection, DirectError> {
        self.connect()
    }
}

/// A paired Machine whose Core serves `connections` connections at work version `work`.
fn machine(connections: usize, work: ProtocolVersion) -> Machine {
    let fixture = Fixture::new();
    fixture.enable();
    let credential = DeviceCredential::generate().unwrap();
    let paired = fixture.enroll(&credential);
    let core = fixture.serve_transfers(connections, work);
    let build = paired.pin.build.clone();
    let machine = spaceterm_client::PairedMachine::new(
        &build,
        [42; 32],
        paired.clone(),
        Arc::new(Dial {
            endpoint: fixture.endpoint(),
            paired,
            credential,
        }),
        Arc::new(|| "Test".into()),
        None,
        Arc::new(|| None),
    )
    .unwrap();
    let scratch = fixture.paths.state.join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    Machine {
        fixture,
        machine,
        scratch,
        core,
    }
}

impl Machine {
    fn transfers(&self) -> spaceterm_client::transfer::Transfers {
        self.machine.transfers(Default::default())
    }

    fn end(self) {
        self.machine.disconnect();
        drop(self.machine);
        let _ = self.core.join().unwrap();
        drop(self.fixture);
    }
}

#[test]
fn a_paired_client_uploads_to_staging_and_to_a_path_and_gets_the_staged_path_again() {
    let machine = machine(1, WORK);
    crate::transfer::scenarios::uploads_to_staging_and_to_a_path(
        &machine.transfers(),
        &machine.scratch,
        &machine.fixture.paths.uploads(),
    );
    machine.end();
}

#[test]
fn a_paired_client_downloads_a_file_and_a_folder_tree() {
    let machine = machine(1, WORK);
    crate::transfer::scenarios::downloads_a_file_and_a_tree(&machine.transfers(), &machine.scratch);
    machine.end();
}

#[test]
fn a_paired_upload_resumes_on_a_new_connection_after_its_connection_is_severed() {
    let machine = machine(2, WORK);
    let severed = machine.machine.clone();
    crate::transfer::scenarios::an_upload_resumes_after_its_connection_is_severed(
        &machine.transfers(),
        &machine.scratch,
        move || severed.disconnect(),
    );
    machine.end();
}

#[test]
fn paired_uploads_of_one_file_take_turns_on_its_partial_file() {
    let machine = machine(1, WORK);
    crate::transfer::scenarios::uploads_of_one_file_take_turns(
        &machine.transfers(),
        &machine.scratch,
    );
    machine.end();
}

#[test]
fn cancelling_a_paired_upload_discards_its_partial_file() {
    let machine = machine(1, WORK);
    crate::transfer::scenarios::cancel_discards_the_partial(
        &machine.transfers(),
        &machine.scratch,
        &machine.fixture.paths.uploads(),
    );
    machine.end();
}

#[test]
fn a_paired_core_at_work_3_1_answers_transfers_as_unsupported() {
    let machine = machine(1, ProtocolVersion { major: 3, minor: 1 });
    crate::transfer::scenarios::transfers_are_unsupported(&machine.transfers(), &machine.scratch);
    machine.end();
}
