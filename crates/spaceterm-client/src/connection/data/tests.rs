use super::*;
use crate::transfer::StreamToken;
use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::Duration;

/// One direction of an in-memory carrier: the streams one end opened.
#[derive(Default)]
struct Wire {
    streams: Vec<WireStream>,
}

#[derive(Default)]
struct WireStream {
    bytes: VecDeque<u8>,
    accepted: bool,
    finished: bool,
    /// Abandoned by its writer.
    reset: bool,
    /// Abandoned by its reader.
    stopped: bool,
}

/// One end of an in-memory carrier with data streams. A stream holds `capacity` bytes, as a
/// peer's credit bounds a real one, and the end may have `credit` streams open.
struct End {
    written: Arc<Mutex<Wire>>,
    read: Arc<Mutex<Wire>>,
    capacity: usize,
    credit: Arc<Mutex<usize>>,
}

/// Handles of streams the peer opened, apart from this end's own.
const PEER: u64 = 1 << 32;

impl DataStreams for End {
    fn enable(&mut self, _: usize) {}

    fn accept(&mut self) -> Option<DataStream> {
        let mut wire = self.read.lock().unwrap();
        let index = wire.streams.iter().position(|stream| !stream.accepted)?;
        wire.streams[index].accepted = true;
        Some(DataStream(PEER | index as u64))
    }

    fn read(&mut self, stream: DataStream, into: &mut Vec<u8>, max: usize) -> DataRead {
        let mut wire = self.read.lock().unwrap();
        let stream = &mut wire.streams[(stream.0 & !PEER) as usize];
        if stream.reset {
            return DataRead::Abandoned;
        }
        if stream.bytes.is_empty() {
            return if stream.finished {
                DataRead::Ended
            } else {
                DataRead::Blocked
            };
        }
        let count = stream.bytes.len().min(max);
        into.extend(stream.bytes.drain(..count));
        DataRead::Bytes
    }

    fn open(&mut self) -> Option<DataStream> {
        let mut wire = self.written.lock().unwrap();
        let open = wire
            .streams
            .iter()
            .filter(|stream| !stream.finished && !stream.reset && !stream.stopped)
            .count();
        if open >= *self.credit.lock().unwrap() {
            return None;
        }
        wire.streams.push(WireStream::default());
        Some(DataStream(wire.streams.len() as u64 - 1))
    }

    fn write(&mut self, stream: DataStream, bytes: &[u8]) -> DataWrite {
        let mut wire = self.written.lock().unwrap();
        let stream = &mut wire.streams[stream.0 as usize];
        if stream.stopped {
            return DataWrite::Abandoned;
        }
        let count = self
            .capacity
            .saturating_sub(stream.bytes.len())
            .min(bytes.len());
        if count == 0 {
            return DataWrite::Blocked;
        }
        stream.bytes.extend(&bytes[..count]);
        DataWrite::Wrote(count)
    }

    fn finish(&mut self, stream: DataStream) {
        self.written.lock().unwrap().streams[stream.0 as usize].finished = true;
    }

    fn abandon(&mut self, stream: DataStream) {
        if stream.0 & PEER != 0 {
            self.read.lock().unwrap().streams[(stream.0 & !PEER) as usize].stopped = true;
        } else {
            self.written.lock().unwrap().streams[stream.0 as usize].reset = true;
        }
    }
}

/// Two tables over one in-memory carrier, pumped by a thread as two I/O threads would.
struct Pair {
    client: DataTable,
    core: DataTable,
    /// Streams the Core may still accept from the client.
    credit: Arc<Mutex<usize>>,
    /// The bytes the wire holds from the client, to see the back-pressure.
    wire: Arc<Mutex<Wire>>,
    stop: mpsc::Sender<()>,
    pump: Option<std::thread::JoinHandle<()>>,
}

impl Pair {
    fn new(capacity: usize) -> Self {
        let (ring, bell) = mpsc::channel();
        let wake = |ring: &mpsc::Sender<()>| {
            let ring = Mutex::new(ring.clone());
            Arc::new(move || {
                let _ = ring.lock().unwrap().send(());
            }) as Arc<dyn Wake>
        };
        let (client, core) = (DataTable::new(wake(&ring)), DataTable::new(wake(&ring)));
        let (up, down) = (Arc::<Mutex<Wire>>::default(), Arc::<Mutex<Wire>>::default());
        let credit = Arc::new(Mutex::new(MAX_DATA_STREAMS));
        let mut client_end = End {
            written: Arc::clone(&up),
            read: Arc::clone(&down),
            capacity,
            credit: Arc::clone(&credit),
        };
        let mut core_end = End {
            written: down,
            read: Arc::clone(&up),
            capacity,
            credit: Arc::new(Mutex::new(MAX_DATA_STREAMS)),
        };
        let (stop, stopped) = mpsc::channel();
        let tables = (client.clone(), core.clone());
        let pump = std::thread::spawn(move || {
            while stopped.try_recv() == Err(mpsc::TryRecvError::Empty) {
                tables.0.pump(&mut client_end, None);
                tables.1.pump(&mut core_end, None);
                // Either end's bytes may have made work for the other.
                let _ = bell.recv_timeout(Duration::from_millis(1));
            }
        });
        Self {
            client,
            core,
            credit,
            wire: up,
            stop,
            pump: Some(pump),
        }
    }

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        self.client.close();
        self.core.close();
        let _ = self.stop.send(());
        if let Some(pump) = self.pump.take() {
            let _ = pump.join();
        }
    }
}

fn bytes(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| seed.wrapping_add((index % 253) as u8))
        .collect()
}

fn header(token: u8, offset: u64) -> StreamHeader {
    StreamHeader {
        stream: StreamToken([token; 16]),
        offset,
    }
}

#[test]
fn a_stream_carries_items_back_to_back_and_ends_after_the_last() {
    let pair = Pair::new(64 * 1024);
    let (first, second) = (bytes(1, 3_000_000), bytes(2, 17));
    let writer = {
        let (client, first, second) = (pair.client.clone(), first.clone(), second.clone());
        std::thread::spawn(move || {
            let mut stream = client.open().unwrap();
            write_item_header(Kind::UploadStream, &header(1, 0), &mut stream).unwrap();
            stream.write_all(&first).unwrap();
            write_item_header(Kind::UploadStream, &header(2, 5), &mut stream).unwrap();
            stream.write_all(&second).unwrap();
            stream.finish()
        })
    };
    let mut stream = pair.core.accept(Pair::deadline()).unwrap();
    let mut item = |expected: StreamHeader, len: usize| {
        let got = read_item_header(Kind::UploadStream, &mut stream).unwrap();
        assert_eq!(got, Some(expected));
        let mut read = vec![0; len];
        stream.read_exact(&mut read).unwrap();
        read
    };
    assert_eq!(item(header(1, 0), first.len()), first);
    assert_eq!(item(header(2, 5), second.len()), second);
    assert_eq!(
        read_item_header(Kind::UploadStream, &mut stream).unwrap(),
        None
    );
    writer.join().unwrap().unwrap();
}

#[test]
fn a_reader_that_does_not_read_holds_its_writer_back() {
    let pair = Pair::new(64 * 1024);
    let (sent, progress) = mpsc::channel();
    let writer = {
        let client = pair.client.clone();
        std::thread::spawn(move || {
            let mut stream = client.open().unwrap();
            let chunk = bytes(3, 100_000);
            for _ in 0..100 {
                if stream.write_all(&chunk).is_err() {
                    return;
                }
                let _ = sent.send(());
            }
        })
    };
    let reader = pair.core.accept(Pair::deadline()).unwrap();
    // The writer stops once both pipes and the wire are full: far below what it wants to send.
    let mut written = 0;
    while progress.recv_timeout(Duration::from_millis(300)).is_ok() {
        written += 100_000;
    }
    assert!(written <= 2 * PIPE_BYTES + 64 * 1024 + 100_000, "{written}");
    assert!(pair.wire.lock().unwrap().streams[0].bytes.len() <= 64 * 1024);
    // Abandoning the stream frees the writer.
    drop(reader);
    writer.join().unwrap();
}

#[test]
fn an_abandoned_stream_fails_its_other_end() {
    let pair = Pair::new(64 * 1024);
    // The writer gives up mid-item.
    let mut stream = pair.client.open().unwrap();
    stream.write_all(&bytes(4, 1000)).unwrap();
    let mut reader = pair.core.accept(Pair::deadline()).unwrap();
    let mut read = vec![0; 1000];
    reader.read_exact(&mut read).unwrap();
    drop(stream);
    assert_eq!(
        reader.read(&mut read).unwrap_err().kind(),
        io::ErrorKind::ConnectionAborted
    );

    // The reader gives up.
    let mut stream = pair.client.open().unwrap();
    stream.write_all(&bytes(5, 10)).unwrap();
    drop(pair.core.accept(Pair::deadline()).unwrap());
    let failed = loop {
        if let Err(error) = stream.write_all(&bytes(5, 10_000)) {
            break error;
        }
    };
    assert_eq!(failed.kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(
        stream.finish().unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
}

#[test]
fn a_stream_waits_for_the_peers_credit_and_the_table_bounds_its_own() {
    let pair = Pair::new(64 * 1024);
    *pair.credit.lock().unwrap() = 0;
    let mut waiting = pair.client.open().unwrap();
    waiting.write_all(b"early").unwrap();
    assert!(
        pair.core
            .accept(Instant::now() + Duration::from_millis(50))
            .is_none()
    );
    *pair.credit.lock().unwrap() = 1;
    let finished = std::thread::spawn(move || waiting.finish());
    let mut reader = pair.core.accept(Pair::deadline()).unwrap();
    let mut read = Vec::new();
    reader.read_to_end(&mut read).unwrap();
    assert_eq!(read, b"early");
    finished.join().unwrap().unwrap();

    // This end writes at most the limit at once, whatever the peer would allow.
    let open: Vec<_> = (0..MAX_DATA_STREAMS)
        .map(|_| pair.client.open().unwrap())
        .collect();
    assert!(pair.client.open().is_none());
    drop(open);
}

#[test]
fn closing_the_table_fails_every_stream_and_opens_no_more() {
    let pair = Pair::new(64 * 1024);
    let mut writer = pair.client.open().unwrap();
    writer.write_all(b"x").unwrap();
    let mut reader = pair.core.accept(Pair::deadline()).unwrap();
    reader.read_exact(&mut [0; 1]).unwrap();
    pair.core.close();
    pair.client.close();
    assert_eq!(
        reader.read(&mut [0; 8]).unwrap_err().kind(),
        io::ErrorKind::ConnectionAborted
    );
    assert_eq!(
        writer.write(b"y").unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    assert!(pair.client.open().is_none());
    assert!(pair.core.accept(Pair::deadline()).is_none());
}

#[test]
fn an_item_header_must_be_a_whole_frame_of_its_kind() {
    let frame = frame::encode_stream_header(Kind::UploadStream, &header(7, 9)).unwrap();
    let read = |kind, bytes: &[u8]| {
        read_item_header(kind, &mut io::Cursor::new(bytes.to_vec())).map_err(|error| error.kind())
    };
    assert_eq!(read(Kind::UploadStream, &frame), Ok(Some(header(7, 9))));
    assert_eq!(read(Kind::UploadStream, &[]), Ok(None));
    assert_eq!(
        read(Kind::UploadStream, &frame[..frame.len() - 1]),
        Err(io::ErrorKind::UnexpectedEof)
    );
    assert_eq!(
        read(Kind::UploadStream, &frame[..3]),
        Err(io::ErrorKind::UnexpectedEof)
    );
    // A download header on an upload stream, a work frame, and raw file bytes.
    assert_eq!(
        read(Kind::DownloadStream, &frame),
        Err(io::ErrorKind::InvalidData)
    );
    let mut ping = frame.clone();
    ping[4] = Kind::ClientPing as u8;
    assert_eq!(
        read(Kind::UploadStream, &ping),
        Err(io::ErrorKind::InvalidData)
    );
    assert_eq!(
        read(Kind::UploadStream, &[0xff; 64]),
        Err(io::ErrorKind::InvalidData)
    );
}

/// A table closed from another thread, as by a revocation, while a stream the peer opened waits
/// for its next pump. No worker starts on that stream.
#[test]
fn a_closed_table_takes_no_stream_that_already_arrived() {
    let wire = Arc::new(Mutex::new(Wire::default()));
    wire.lock().unwrap().streams.push(WireStream {
        bytes: VecDeque::from(vec![7; 16]),
        ..WireStream::default()
    });
    let mut end = End {
        written: Arc::default(),
        read: Arc::clone(&wire),
        capacity: 1024,
        credit: Arc::new(Mutex::new(4)),
    };
    for closed in [true, false] {
        let table = DataTable::new(Arc::new(|| {}));
        if closed {
            table.close();
        }
        let mut started = 0;
        table.pump(&mut end, Some(&mut |_| started += 1));
        assert_eq!(started, usize::from(!closed), "closed: {closed}");
    }
}
