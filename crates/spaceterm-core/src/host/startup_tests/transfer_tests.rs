//! Transfers over account-local IPC: each data stream is a second connection on the same
//! socket, admitted on the Transfer lane.
use super::*;
use crate::protocol::version::{ProtocolVersion, WORK};
use crate::protocol::{Kind, Lane, Refused, ReplyBody};
use spaceterm_client::connection::data::{read_item_header, write_item_header};
use spaceterm_client::work::AdmittedWork;
use spaceterm_protocol::transfer::{
    self, Destination, Entry, EntryKind, EntryPath, EntryStatus, Hash, MachinePath, Mtime, Owner,
    Plan, SourceKind, StreamHeader,
};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;

/// A work link started as a client starts it: with the version its admission selected.
fn work_link(fixture: &Fixture) -> crate::connection::link::CoreLink {
    let mut stream = connect_when_ready(fixture);
    let negotiated = protocol::admit_client(
        &mut stream,
        (&fixture.device, &"Test".into()),
        &fixture.pin,
        "spaceterm-development",
    )
    .unwrap();
    assert_eq!(negotiated.selected, WORK);
    AdmittedWork {
        carrier: Box::new(UnixCarrier::new(stream).unwrap()),
        selected: negotiated.selected,
    }
    .start(Arc::new(|_| {}))
    .unwrap()
}

/// Opens a data connection as the client of [`work_link`], offering `versions`.
fn data_connection(
    fixture: &Fixture,
    versions: &[ProtocolVersion],
) -> Result<(UnixStream, ProtocolVersion), Refused> {
    let mut stream = connect_when_ready(fixture);
    let negotiated = protocol::admit_lane(
        &mut protocol::LocalPreamble(&mut stream),
        (&fixture.device, &"Test".into()).into(),
        &fixture.pin,
        "spaceterm-development",
        (Lane::Transfer, versions),
        Instant::now() + Duration::from_secs(5),
    )?;
    stream.set_nonblocking(false).unwrap();
    // A socket whose peer already closed takes no option, and needs none.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    Ok((stream, negotiated.selected))
}

fn ask(
    link: &crate::connection::link::CoreLink,
    request: transfer::Request,
) -> Result<transfer::Reply, transfer::Error> {
    match link
        .request(Operation::Transfer(request))
        .unwrap()
        .wait()
        .unwrap()
    {
        ReplyBody::Transfer(reply) => reply,
        other => panic!("unexpected reply {other:?}"),
    }
}

fn content(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| seed.wrapping_add((index % 251) as u8))
        .collect()
}

fn hash(bytes: &[u8]) -> Hash {
    Hash::from_blake3(blake3::hash(bytes).as_bytes())
}

fn local(path: &MachinePath) -> PathBuf {
    PathBuf::from(std::ffi::OsStr::from_bytes(&path.0))
}

#[test]
fn an_account_local_upload_travels_on_data_connections_and_resumes_after_one_is_cut() {
    let fixture = Fixture::new();
    let _child = fixture.start();
    let link = work_link(&fixture);
    // An account-local link carries no data streams itself.
    assert!(link.data().is_none());

    let bytes = content(1, 300_000);
    let upload = transfer::Upload {
        destination: Destination::Staging {
            owner: Owner::Client,
        },
        entries: vec![Entry {
            path: EntryPath(b"report.pdf".to_vec()),
            kind: EntryKind::File {
                size: bytes.len() as u64,
                hash: hash(&bytes),
                mode: 0o600,
                mtime: Mtime {
                    seconds: 1_700_000_000,
                    nanos: 0,
                },
            },
        }],
        more: false,
    };
    let Ok(transfer::Reply::Planned { transfer, plans }) =
        ask(&link, transfer::Request::Upload(upload))
    else {
        panic!("the upload opened");
    };
    let Plan::Need { offset: 0, stream } = plans[0].plan else {
        panic!("the file needs its bytes");
    };

    // The first data connection is cut after 100 000 bytes.
    let (mut first, selected) = data_connection(&fixture, &Lane::Transfer.offered()).unwrap();
    assert_eq!(selected, WORK);
    write_item_header(
        Kind::UploadStream,
        &StreamHeader { stream, offset: 0 },
        &mut first,
    )
    .unwrap();
    first.write_all(&bytes[..100_000]).unwrap();
    // The Core closes its end once it has written what arrived.
    first.shutdown(std::net::Shutdown::Write).unwrap();
    assert_eq!(first.read(&mut [0; 8]).unwrap(), 0);
    drop(first);

    // Fresh plans continue from the last byte that arrived.
    let Ok(transfer::Reply::Planned { plans, .. }) =
        ask(&link, transfer::Request::Resume { transfer })
    else {
        panic!("the upload resumed");
    };
    let Plan::Need {
        offset: 100_000,
        stream,
    } = plans[0].plan
    else {
        panic!("the upload continues after its first 100 000 bytes");
    };
    let header = StreamHeader {
        stream,
        offset: 100_000,
    };
    let (mut second, _) = data_connection(&fixture, &Lane::Transfer.offered()).unwrap();
    write_item_header(Kind::UploadStream, &header, &mut second).unwrap();
    second.write_all(&bytes[100_000..]).unwrap();
    second.shutdown(std::net::Shutdown::Write).unwrap();

    let Ok(transfer::Reply::Committed(committed)) =
        ask(&link, transfer::Request::Commit { transfer })
    else {
        panic!("the commit was answered");
    };
    assert_eq!(committed.statuses, [EntryStatus::Placed]);
    let placed = local(&committed.roots[0].path);
    assert!(placed.starts_with(fixture.paths.uploads()));
    assert_eq!(fs::read(placed).unwrap(), bytes);
    // The Core ends a data connection once its client did.
    assert_eq!(second.read(&mut [0; 8]).unwrap(), 0);
}

/// A client may send a small file and close at once, before the Core's thread reaches the
/// data connection. The bytes are still read, and a commit sent right behind them waits.
#[test]
fn a_data_connection_closed_at_once_still_delivers_its_bytes() {
    let fixture = Fixture::new();
    let _child = fixture.start();
    let link = work_link(&fixture);
    for round in 0..12_u8 {
        let bytes = content(round, 2_000);
        let upload = transfer::Upload {
            destination: Destination::Staging {
                owner: Owner::Client,
            },
            entries: vec![Entry {
                path: EntryPath(format!("small-{round}").into_bytes()),
                kind: EntryKind::File {
                    size: bytes.len() as u64,
                    hash: hash(&bytes),
                    mode: 0o600,
                    mtime: Mtime {
                        seconds: 1_700_000_000,
                        nanos: 0,
                    },
                },
            }],
            more: false,
        };
        let Ok(transfer::Reply::Planned { transfer, plans }) =
            ask(&link, transfer::Request::Upload(upload))
        else {
            panic!("the upload opened");
        };
        let Plan::Need { offset: 0, stream } = plans[0].plan else {
            panic!("the file needs its bytes");
        };
        let (mut data, _) = data_connection(&fixture, &Lane::Transfer.offered()).unwrap();
        let mut item = Vec::new();
        write_item_header(
            Kind::UploadStream,
            &StreamHeader { stream, offset: 0 },
            &mut item,
        )
        .unwrap();
        item.extend_from_slice(&bytes);
        data.write_all(&item).unwrap();
        drop(data);
        let Ok(transfer::Reply::Committed(committed)) =
            ask(&link, transfer::Request::Commit { transfer })
        else {
            panic!("the commit was answered");
        };
        assert_eq!(committed.statuses, [EntryStatus::Placed], "round {round}");
        assert_eq!(fs::read(local(&committed.roots[0].path)).unwrap(), bytes);
    }
}

#[test]
fn an_account_local_download_arrives_on_the_data_connection_that_names_its_file() {
    let fixture = Fixture::new();
    let _child = fixture.start();
    let link = work_link(&fixture);
    let (one, two) = (content(2, 200_000), content(3, 77));
    fs::write(fixture.root.join("one"), &one).unwrap();
    fs::write(fixture.root.join("two"), &two).unwrap();
    let path = |name: &str| MachinePath(fixture.root.join(name).as_os_str().as_bytes().to_vec());
    let download = transfer::Download {
        paths: vec![path("one"), path("two")],
        recurse: false,
    };
    let Ok(transfer::Reply::Manifest { transfer, entries }) =
        ask(&link, transfer::Request::Download(download))
    else {
        panic!("the download opened");
    };
    let token = |entry: usize| match entries[entry].kind {
        SourceKind::File { stream, .. } => stream,
        _ => panic!("a file"),
    };

    // One data connection carries both files, each named by the client and then sent by the
    // Core once its Pull arrived.
    let (mut data, _) = data_connection(&fixture, &Lane::Transfer.offered()).unwrap();
    for (entry, offset, bytes) in [(0, 50_000_u64, &one), (1, 0, &two)] {
        let header = StreamHeader {
            stream: token(entry),
            offset,
        };
        write_item_header(Kind::UploadStream, &header, &mut data).unwrap();
        let pulled = link
            .request(Operation::Transfer(transfer::Request::Pull {
                transfer,
                entry: entry as u32,
                offset,
            }))
            .unwrap();
        assert_eq!(
            read_item_header(Kind::DownloadStream, &mut data).unwrap(),
            Some(header)
        );
        let mut received = vec![0; bytes.len() - offset as usize];
        data.read_exact(&mut received).unwrap();
        assert_eq!(received, bytes[offset as usize..]);
        let ReplyBody::Transfer(pulled) = pulled.wait().unwrap() else {
            panic!("a transfer reply");
        };
        assert_eq!(pulled, Ok(transfer::Reply::Pulled { hash: hash(bytes) }));
    }
    assert_eq!(
        ask(&link, transfer::Request::Cancel { transfer }),
        Ok(transfer::Reply::Cancelled)
    );
}

/// A data connection joins only a Core and a client that both carry Transfers.
#[test]
fn a_transfer_lane_hello_below_work_3_2_joins_nothing() {
    let fixture = Fixture::new();
    let _child = fixture.start();
    let before = ProtocolVersion { major: 3, minor: 1 };
    let (mut data, selected) = data_connection(&fixture, &[before]).unwrap();
    assert_eq!(selected, before);
    // The Core answered the Hello and then closed, having read nothing more.
    assert_eq!(data.read(&mut [0; 8]).unwrap(), 0);
}

/// Data connections have their own budget. It fills without touching the work connections,
/// and it is still there when every work place is taken.
#[test]
fn data_connections_have_their_own_budget_beside_the_work_connections() {
    let fixture = Fixture::new();
    let _child = fixture.start();
    let budget = crate::transfer::MAX_TRANSFER_CONNECTIONS;
    let open = || data_connection(&fixture, &Lane::Transfer.offered());
    let mut held: Vec<_> = (0..budget).map(|_| open().unwrap()).collect();
    assert!(matches!(open(), Err(Refused::Failed(CoreError::Capacity))));
    // A full Transfer budget takes no work place.
    let link = work_link(&fixture);
    assert!(matches!(
        ask(&link, transfer::Request::Capabilities),
        Ok(transfer::Reply::Capabilities(_))
    ));
    drop(link);
    // A place returns once its connection ended.
    held.pop();
    let again = |open: &dyn Fn() -> Result<(UnixStream, ProtocolVersion), Refused>| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match open() {
                Ok(connection) => return connection,
                Err(Refused::Failed(CoreError::Capacity)) => {
                    assert!(Instant::now() < deadline, "no place returned");
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(other) => panic!("unexpected refusal {other:?}"),
            }
        }
    };
    held.push(again(&open));
    drop(held);

    // With every work place taken, a data connection still joins, and a work connection
    // still learns that the Core is full.
    let mut working = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while working.len() < 64 {
        let mut stream = connect_when_ready(&fixture);
        let admitted = protocol::admit_service_lane(
            &mut protocol::LocalPreamble(&mut stream),
            (&fixture.device, &"Capacity test".into()).into(),
            &fixture.pin,
            "spaceterm-development",
            Instant::now() + Duration::from_secs(5),
        );
        match admitted {
            Ok(_) => working.push(stream),
            // The data connections above still leave.
            Err(_) => assert!(Instant::now() < deadline, "the work places never filled"),
        }
    }
    let joined = again(&open);
    let mut refused = connect_when_ready(&fixture);
    assert_eq!(
        protocol::admit_client(
            &mut refused,
            (&fixture.device, &"Capacity test".into()),
            &fixture.pin,
            "spaceterm-development",
        ),
        Err(Refused::Failed(CoreError::Capacity))
    );
    drop((joined, working));
}

/// A client's `Transfers` over this account's own route: the engine, the work link and its
/// data connections against a running Core.
#[cfg(feature = "client")]
mod engine {
    use super::*;
    use crate::transfer::scenarios;

    struct Local {
        fixture: Arc<Fixture>,
        core: Arc<Mutex<Option<ChildGuard>>>,
        connection: crate::MachineConnection,
        scratch: PathBuf,
    }

    fn local() -> Local {
        let fixture = Arc::new(Fixture::new());
        let core = Arc::new(Mutex::new(Some(fixture.start())));
        drop(connect_when_ready(&fixture));
        let connection = crate::MachineConnection::with_paths(fixture.paths.clone()).unwrap();
        connection.setup().unwrap();
        let scratch = fixture.root.join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        Local {
            fixture,
            core,
            connection,
            scratch,
        }
    }

    impl Local {
        fn transfers(&self) -> spaceterm_client::transfer::Transfers {
            self.connection.transfers(Default::default())
        }
    }

    #[test]
    fn a_local_client_uploads_to_staging_and_to_a_path_and_gets_the_staged_path_again() {
        let local = local();
        scenarios::uploads_to_staging_and_to_a_path(
            &local.transfers(),
            &local.scratch,
            &local.fixture.paths.uploads(),
        );
    }

    #[test]
    fn a_local_client_downloads_a_file_and_a_folder_tree() {
        let local = local();
        scenarios::downloads_a_file_and_a_tree(&local.transfers(), &local.scratch);
    }

    /// The Core is killed mid-upload and started again. Its transfers are gone with it, so the
    /// upload opens again, and its partial file still continues by digest.
    #[test]
    fn a_local_upload_resumes_its_partial_file_after_the_core_restarts() {
        let local = local();
        let (fixture, core) = (Arc::clone(&local.fixture), Arc::clone(&local.core));
        scenarios::an_upload_resumes_after_its_connection_is_severed(
            &local.transfers(),
            &local.scratch,
            move || {
                let mut core = core.lock().unwrap();
                // Killed and reaped before its successor starts.
                *core = None;
                *core = Some(fixture.start());
            },
        );
    }

    #[test]
    fn local_uploads_of_one_file_take_turns_on_its_partial_file() {
        let local = local();
        scenarios::uploads_of_one_file_take_turns(&local.transfers(), &local.scratch);
    }

    #[test]
    fn cancelling_a_local_upload_discards_its_partial_file() {
        let local = local();
        scenarios::cancel_discards_the_partial(
            &local.transfers(),
            &local.scratch,
            &local.fixture.paths.uploads(),
        );
    }
}
