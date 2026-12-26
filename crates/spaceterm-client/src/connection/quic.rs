//! The QUIC carrier: noq-proto, n0's fork of quinn's protocol state machine, driven on the
//! connection's own I/O thread.
//!
//! - **No runtime.** noq-proto does no I/O. Each connection's thread reads and writes UDP itself,
//!   so a frame crosses no other thread on the client. On the server the listener's sockets, one
//!   per address family on every interface, carry every connection: a thread of the listener
//!   reads them and hands each datagram to its connection's thread, which sends its own
//!   datagrams directly.
//! - **Pinned keys.** TLS 1.3 runs inside QUIC with the same pinned server certificate as before.
//!   The client presents a self-signed certificate of its device key, which the server compares
//!   with the enrolled key. The callers build both rustls configurations.
//! - **Streams.** L0 is the bidirectional stream the server opens for pairing and admission. The
//!   server opens one unidirectional stream for L1 and one for L2 when it first sends at that
//!   level; such a stream starts with its level byte. Frames follow back to back with their length
//!   prefix, as on the Unix socket. A lost packet stalls only its own level.
//! - **Data streams.** A Transfer's file bytes travel on unidirectional streams of their own,
//!   each starting with the label byte 3, once [`DataStreams::enable`] allowed them after an
//!   admission that selected Transfers. Until then a stream with that label is a violation.
//!   They send below every level, so a frame never waits behind file bytes, and the
//!   connection's credit grows by a whole stream window for each of them, so they never take
//!   credit from a level. See [`super::data`].
//! - **Ordering.** Frames of one level arrive in the order they were offered. The client sends
//!   every level on L0, so a cancellation or an edit acknowledgement never overtakes its request.
//!   On close the server finishes all three streams, opening any it never used, and the client
//!   holds the server's goodbye until L1 and L2 have ended, so a goodbye never overtakes frames
//!   in flight.
//! - **Draining.** A server connection whose thread ends drains on the listener's thread, which
//!   sends the close again when the peer's packets show it was lost, so a lost close never reads
//!   as a stateless reset.
//! - **Readiness.** The carrier reports its socket or bell as readable when datagrams arrive, and
//!   QUIC's next timer as a deadline. Write progress needs incoming acknowledgements, so the same
//!   descriptor is the progress descriptor. A client also reports its route-change signal and the
//!   next check of its preferred local address, from [`super::path`].
use super::carrier::{Carrier, CarrierError, Flush, Offer, Priority, Readiness};
use super::data::{DataRead, DataStream, DataStreams, DataWrite};
use super::path::{PathSignal, PathWatch};
use crate::WaitLimit;
use crate::protocol::frame::FrameReader;
use crate::protocol::{RawFrame, limits};
use crate::wait::CANCELLATION_POLL;
use bytes::BytesMut;
use noq_proto::congestion::{Controller, ControllerFactory, CubicConfig};
use noq_proto::{
    AckFrequencyConfig, ClientConfig, Connection, ConnectionError, ConnectionHandle, DatagramEvent,
    Dir, Endpoint, EndpointConfig, Event, FourTuple, RttEstimator, StreamEvent, StreamId,
    TransportConfig, VarInt,
};
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::mem::ManuallyDrop;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::os::fd::{AsRawFd, RawFd};
#[cfg(any(test, feature = "core-transport"))]
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub use spaceterm_protocol::direct::wire::ALPN;

#[cfg(any(test, feature = "core-transport"))]
mod listener;
#[cfg(any(test, feature = "core-transport"))]
pub use listener::QuicListener;
#[cfg(any(test, feature = "core-transport"))]
use listener::{Route, Shared, drain_bell, ring};
#[cfg(any(test, feature = "core-transport"))]
use noq_proto::ServerConfig;
/// Received frame bytes that `receive` has not taken yet. Above it the carrier stops reading
/// streams, so the peer's sending waits on QUIC flow control.
const INBOUND_BYTES: usize = 2 * limits::MAX_FRAME_BYTES;
/// Largest UDP payload either side accepts: noq's default, an Ethernet MTU without the IP and UDP
/// headers. Every endpoint advertises it, so a longer datagram is not QUIC's and is cut short.
const DATAGRAM_BYTES: usize = 1472;
/// Datagrams and bytes routed to one server connection that its thread has not taken yet. Above
/// either, the listener drops datagrams as a full socket buffer would; QUIC retransmits.
#[cfg(any(test, feature = "core-transport"))]
const ROUTED_DATAGRAMS: usize = 256;
#[cfg(any(test, feature = "core-transport"))]
const ROUTED_BYTES: usize = ROUTED_DATAGRAMS * DATAGRAM_BYTES;
/// Each side's flow-control credit for the whole connection until admission: the pairing and
/// admission messages and nothing more, so an unauthenticated peer can make the other buffer
/// little.
const ADMISSION_WINDOW: u32 = 64 * 1024;
/// The connection's credit after admission: one largest frame on each of two streams.
const ADMITTED_WINDOW: u32 = 2 * limits::MAX_FRAME_BYTES as u32;
/// What one stream holds unread at most, and so what a data stream sends each round trip:
/// 2 MiB carry 20 MiB a second over a 100 ms path. It is no larger because noq-proto ends a
/// connection whose stream holds more than 1024 separate spans out of order, and bounds a
/// stream to them once it buffers more than 2048 frames. A receiver that falls behind loses
/// every other datagram, so a window must hold fewer than 2048 frames of the smallest packet
/// QUIC allows: 2 MiB hold 1800. The connection's credit still bounds every stream until
/// [`DataStreams::enable`] raises it.
const STREAM_WINDOW: u32 = 2 * 1024 * 1024;
/// The first byte of a Transfer data stream, after the level bytes 1 and 2.
const DATA_LABEL: u8 = 3;
/// How a data stream sends relative to the levels: after all of them.
const DATA_PRIORITY: i32 = -1;
/// Connections whose handshake started and that the host has not taken yet.
#[cfg(any(test, feature = "core-transport"))]
const MAX_PENDING: usize = 32;
/// Closed server connections the listener keeps draining at once. Past it a closed connection is
/// forgotten at once, and a peer that lost its close sees a stateless reset.
#[cfg(any(test, feature = "core-transport"))]
const MAX_DRAINING: usize = 64;
/// How long a closed server connection drains: at least QUIC's three probe timeouts, and at least
/// [`DRAIN_MIN`], so a peer whose probe timer backed off while the close was lost still reaches
/// it, but never past [`DRAIN_MAX`].
#[cfg(any(test, feature = "core-transport"))]
const DRAIN_MIN: Duration = Duration::from_secs(1);
#[cfg(any(test, feature = "core-transport"))]
const DRAIN_MAX: Duration = Duration::from_secs(3);
/// Datagrams a draining connection sends in answer to its peer: QUIC resends the close for every
/// packet that arrives, and this bounds what a peer can make the server send.
#[cfg(any(test, feature = "core-transport"))]
const DRAIN_SENDS: usize = 8;
/// How long a client tries each address but the last. QUIC's first probe timeout is about one
/// second at its initial 333 ms round-trip estimate, so one lost Initial packet or Retry is sent
/// again, and its answer has another second to arrive, before the client moves on.
const ADDRESS_LIMIT: Duration = Duration::from_secs(2);
/// The server name every client sends. The pinned certificate, not a name, authenticates.
pub const MACHINE_NAME: &str = "spaceterm.invalid";
/// How long a retired listener keeps routing to connections that have not ended. Its sockets
/// then close, so slow work that still holds one of them, such as a download a severed service
/// lane runs, never keeps the address from the listener that replaces it.
pub const RETIRE_LIMIT: Duration = Duration::from_secs(5);

/// Bytes read from a socket at once: one datagram, or several the kernel coalesced.
const RECEIVE_BYTES: usize = 64 * 1024;

/// How long a server connection waits before it sends a datagram again that its listener's full
/// socket refused.
#[cfg(any(test, feature = "core-transport"))]
const STASH_RETRY: Duration = Duration::from_millis(2);

/// Failures before the carrier exists. Classifications only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum QuicError {
    #[error("the QUIC configuration is invalid")]
    Configuration,
    #[error("the QUIC connection failed")]
    Transport,
    #[error("the QUIC connection timed out")]
    TimedOut,
    #[error("the peer closed the QUIC connection")]
    Closed,
    #[error("the TLS handshake was refused")]
    Refused,
    #[error("the peer speaks another protocol")]
    Incompatible,
    #[error("the address is in use")]
    AddressInUse,
    #[error("the address is not on this computer")]
    AddressNotAssigned,
}

fn transport() -> Arc<TransportConfig> {
    // Terminal traffic is a few packets at a time, so most losses are tail losses that only a
    // probe timeout recovers. Asking the peer to acknowledge every packet at once keeps its
    // acknowledgement delay out of that timeout.
    let mut acknowledgements = AckFrequencyConfig::default();
    acknowledgements
        .ack_eliciting_threshold(VarInt::from_u32(0))
        .max_ack_delay(Some(Duration::from_millis(1)));
    let mut config = TransportConfig::default();
    config
        // The server opens the one L0 stream; each side opens one stream per other level.
        .max_concurrent_bidi_streams(VarInt::from_u32(1))
        .max_concurrent_uni_streams(VarInt::from_u32(2))
        .ack_frequency_config(Some(acknowledgements))
        .congestion_controller_factory(Arc::new(Floored(Arc::default())))
        // Routers forget idle UDP flows after about 30 seconds.
        .keep_alive_interval(Some(Duration::from_secs(10)))
        // No unreliable datagrams. The connection holds only what admission needs until the
        // carrier raises it, which bounds every stream below its own window.
        .datagram_receive_buffer_size(None)
        .stream_receive_window(VarInt::from_u32(STREAM_WINDOW))
        .receive_window(VarInt::from_u32(ADMISSION_WINDOW));
    Arc::new(config)
}

fn endpoint_config() -> Arc<EndpointConfig> {
    let mut config = EndpointConfig::default();
    // Matches what the listener and clients read at once.
    let _ = config.max_udp_payload_size(DATAGRAM_BYTES as u16);
    Arc::new(config)
}

/// A client configuration from rustls, which must offer [`ALPN`].
pub fn client_config(tls: rustls::ClientConfig) -> Result<ClientConfig, QuicError> {
    let crypto = noq_proto::crypto::rustls::QuicClientConfig::try_from(Arc::new(tls))
        .map_err(|_| QuicError::Configuration)?;
    let mut config = ClientConfig::new(Arc::new(crypto));
    config.transport_config(transport());
    Ok(config)
}

/// A server configuration from rustls, which must offer [`ALPN`].
#[cfg(any(test, feature = "core-transport"))]
pub fn server_config(tls: rustls::ServerConfig) -> Result<Arc<ServerConfig>, QuicError> {
    let crypto = noq_proto::crypto::rustls::QuicServerConfig::try_from(Arc::new(tls))
        .map_err(|_| QuicError::Configuration)?;
    let mut config = ServerConfig::with_crypto(Arc::new(crypto));
    config.transport_config(transport());
    Ok(Arc::new(config))
}

/// Packets the congestion window always allows.
const FLOOR_PACKETS: u64 = 10;

/// Builds Cubic with a window of at least [`FLOOR_PACKETS`]. Cubic grows only while the window
/// limits sending, and terminal traffic rarely fills it, so random loss alone ratchets it down to
/// two packets and a screen of output then waits a round trip. The floor equals the usual initial
/// window.
#[derive(Debug)]
struct Floored(Arc<CubicConfig>);

impl ControllerFactory for Floored {
    fn build(self: Arc<Self>, now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        Box::new(Floor {
            inner: Arc::clone(&self.0).build(now, current_mtu),
            mtu: current_mtu,
        })
    }
}

#[derive(Debug)]
struct Floor {
    inner: Box<dyn Controller>,
    mtu: u16,
}

impl Controller for Floor {
    fn on_sent(&mut self, now: Instant, bytes: u64, largest: u64) {
        self.inner.on_sent(now, bytes, largest);
    }
    fn on_packet_sent(&mut self, now: Instant, bytes: u16, packet: u64) {
        self.inner.on_packet_sent(now, bytes, packet);
    }
    fn on_cwnd_limited(&mut self) {
        self.inner.on_cwnd_limited();
    }
    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        packet: u64,
        app_limited: bool,
        rtt: &RttEstimator,
    ) {
        self.inner
            .on_ack(now, sent, bytes, packet, app_limited, rtt);
    }
    fn on_end_acks(
        &mut self,
        now: Instant,
        in_flight: u64,
        app_limited: bool,
        largest: Option<u64>,
    ) {
        self.inner.on_end_acks(now, in_flight, app_limited, largest);
    }
    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        persistent: bool,
        ecn: bool,
        lost: u64,
        largest: u64,
    ) {
        self.inner
            .on_congestion_event(now, sent, persistent, ecn, lost, largest);
    }
    fn on_packet_lost(&mut self, bytes: u16, packet: u64, now: Instant) {
        self.inner.on_packet_lost(bytes, packet, now);
    }
    fn on_spurious_congestion_event(&mut self) {
        self.inner.on_spurious_congestion_event();
    }
    fn on_mtu_update(&mut self, mtu: u16) {
        self.mtu = mtu;
        self.inner.on_mtu_update(mtu);
    }
    fn on_ack_frequency_update(&mut self, threshold: u64, delay: Duration) {
        self.inner.on_ack_frequency_update(threshold, delay);
    }
    fn window(&self) -> u64 {
        self.inner.window().max(FLOOR_PACKETS * u64::from(self.mtu))
    }
    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Self {
            inner: self.inner.clone_box(),
            mtu: self.mtu,
        })
    }
    fn initial_window(&self) -> u64 {
        self.inner.initial_window()
    }
    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }
}

/// A nonblocking UDP socket with noq-udp's options: the destination address of each received
/// datagram, so a server answers from the address the client dialed, and don't-fragment, so path
/// MTU discovery never passes a probe in fragments.
struct Udp {
    socket: UdpSocket,
    state: noq_udp::UdpSocketState,
    #[cfg(any(test, feature = "core-transport"))]
    ipv4: bool,
    /// The server a client's socket is connected to.
    connected: Option<SocketAddr>,
}

impl Udp {
    /// Binds `address`. An IPv6 socket takes only IPv6, so the IPv4 wildcard of the same port
    /// stays free for a socket of its own.
    fn bind(address: SocketAddr) -> Result<Self, QuicError> {
        let domain = socket2::Domain::for_address(address);
        let socket = socket2::Socket::new(domain, socket2::Type::DGRAM, None)
            .map_err(|_| QuicError::Transport)?;
        if address.is_ipv6() {
            socket.set_only_v6(true).map_err(|_| QuicError::Transport)?;
        }
        socket
            .bind(&address.into())
            .map_err(|error| match error.kind() {
                ErrorKind::AddrInUse => QuicError::AddressInUse,
                ErrorKind::AddrNotAvailable => QuicError::AddressNotAssigned,
                _ => QuicError::Transport,
            })?;
        let socket = UdpSocket::from(socket);
        socket
            .set_nonblocking(true)
            .map_err(|_| QuicError::Transport)?;
        let state =
            noq_udp::UdpSocketState::new((&socket).into()).map_err(|_| QuicError::Transport)?;
        Ok(Self {
            socket,
            state,
            #[cfg(any(test, feature = "core-transport"))]
            ipv4: address.is_ipv4(),
            connected: None,
        })
    }

    /// A client's socket, bound by the system and connected to `peer`, which keeps the kernel's
    /// route lookup off every send.
    fn client(peer: SocketAddr) -> Result<Self, QuicError> {
        let local: SocketAddr = if peer.is_ipv4() {
            (std::net::Ipv4Addr::UNSPECIFIED, 0).into()
        } else {
            (std::net::Ipv6Addr::UNSPECIFIED, 0).into()
        };
        let mut udp = Self::bind(local)?;
        udp.socket.connect(peer).map_err(|_| QuicError::Transport)?;
        udp.connected = Some(peer);
        Ok(udp)
    }

    /// Sends one datagram from `source`, when known. macOS refuses an explicit address on a
    /// connected socket, so a client sends plainly.
    fn send(
        &self,
        bytes: &[u8],
        destination: SocketAddr,
        source: Option<std::net::IpAddr>,
    ) -> std::io::Result<()> {
        if self.connected == Some(destination) {
            return self.socket.send(bytes).map(drop);
        }
        #[cfg(all(target_os = "macos", any(test, feature = "core-transport")))]
        if let (Some(std::net::IpAddr::V4(source)), SocketAddr::V4(destination)) =
            (source, destination)
        {
            return send_from(&self.socket, bytes, destination, source);
        }
        self.state.try_send(
            (&self.socket).into(),
            &noq_udp::Transmit {
                destination,
                ecn: None,
                contents: bytes,
                segment_size: None,
                src_ip: source,
            },
        )
    }

    /// Reads one batch of datagrams into `buffer` and hands each to `each` with its sender and
    /// the local address it reached. Datagrams the kernel coalesced are split again; one longer
    /// than [`DATAGRAM_BYTES`] is not QUIC's and is dropped.
    fn receive(
        &self,
        buffer: &mut [u8],
        mut each: impl FnMut(SocketAddr, Option<std::net::IpAddr>, &[u8]),
    ) -> std::io::Result<()> {
        let mut meta = [noq_udp::RecvMeta::default()];
        let count = self.state.recv(
            (&self.socket).into(),
            &mut [std::io::IoSliceMut::new(buffer)],
            &mut meta,
        )?;
        for meta in &meta[..count] {
            let stride = meta.stride.max(1);
            for datagram in buffer[..meta.len].chunks(stride) {
                if datagram.len() <= DATAGRAM_BYTES {
                    each(meta.addr, meta.dst_ip, datagram);
                }
            }
        }
        Ok(())
    }

    fn fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }

    #[cfg(any(test, feature = "core-transport"))]
    fn port(&self) -> Option<u16> {
        self.socket.local_addr().ok().map(|address| address.port())
    }
}

/// Sends one IPv4 datagram from `source`. macOS ignores the `IP_RECVDSTADDR` source that noq-udp
/// encodes and honors only `IP_PKTINFO`, so without this a socket on every interface would answer
/// from whichever address the system routes from, and the client would drop the answer.
#[cfg(all(target_os = "macos", any(test, feature = "core-transport")))]
fn send_from(
    socket: &UdpSocket,
    bytes: &[u8],
    destination: std::net::SocketAddrV4,
    source: std::net::Ipv4Addr,
) -> std::io::Result<()> {
    let address = socket2::SockAddr::from(destination);
    let mut iovec = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    let info = libc::in_pktinfo {
        ipi_ifindex: 0,
        ipi_spec_dst: libc::in_addr {
            s_addr: u32::from_ne_bytes(source.octets()),
        },
        ipi_addr: libc::in_addr { s_addr: 0 },
    };
    let info_bytes = std::mem::size_of::<libc::in_pktinfo>() as libc::c_uint;
    // Aligned for `cmsghdr`, and larger than one header with its `in_pktinfo`.
    let mut control = [0_u64; 8];
    // SAFETY: an all-zero `msghdr` is valid; every pointer set below outlives the call.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_name = address.as_ptr().cast_mut().cast();
    message.msg_namelen = address.len();
    message.msg_iov = &mut iovec;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    // SAFETY: CMSG_SPACE only computes a length.
    message.msg_controllen = unsafe { libc::CMSG_SPACE(info_bytes) } as _;
    // SAFETY: the control buffer holds one header and its data, so CMSG_FIRSTHDR points inside
    // it and CMSG_DATA has room for `in_pktinfo`, written unaligned.
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::IPPROTO_IP;
        (*header).cmsg_type = libc::IP_PKTINFO;
        (*header).cmsg_len = libc::CMSG_LEN(info_bytes) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<libc::in_pktinfo>(), info);
    }
    loop {
        // SAFETY: `message` describes live buffers for the whole call.
        if unsafe { libc::sendmsg(socket.as_raw_fd(), &message, 0) } >= 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Where a connection's datagrams come from.
enum Side {
    /// A client owns its socket and endpoint.
    Client {
        socket: Udp,
        endpoint: Box<Endpoint>,
        buffer: Vec<u8>,
    },
    /// A server connection receives what the listener routes to it, and rings its bell. It sends
    /// on the listener's sockets.
    #[cfg(any(test, feature = "core-transport"))]
    Server {
        shared: Arc<Shared>,
        route: Arc<Route>,
        bell: UnixStream,
    },
}

/// The QUIC application close code of a connection that SpaceTerm Core cut off because it revoked
/// the client's access. Every other close carries 0. A client that knows no codes reads this one
/// as any other close, reconnects, and is refused as revoked.
const REVOKED: u32 = 1;

/// What the connection's events reported.
struct DriverState {
    connected: bool,
    lost: Option<CarrierError>,
    /// The TLS alert the connection ended with, if any.
    alert: Option<u8>,
    /// Send streams whose data the peer acknowledged after this end finished them, until the
    /// carrier counts its levels among them.
    finished: Vec<StreamId>,
    /// A datagram that would have blocked, retried before any other.
    stashed: Option<(SocketAddr, Option<std::net::IpAddr>, Vec<u8>)>,
    /// When a server connection tries its stashed datagram again.
    #[cfg(any(test, feature = "core-transport"))]
    retry: Option<Instant>,
    transmit: Vec<u8>,
}

impl DriverState {
    fn new() -> Self {
        Self {
            connected: false,
            lost: None,
            alert: None,
            finished: Vec::new(),
            stashed: None,
            #[cfg(any(test, feature = "core-transport"))]
            retry: None,
            transmit: Vec::new(),
        }
    }
}

/// One QUIC connection and its I/O, driven only when its thread calls it.
struct Driver {
    /// Taken only by `Drop`, which hands a server's closed connection to the listener.
    connection: ManuallyDrop<Connection>,
    handle: ConnectionHandle,
    /// The server a client's socket is connected to.
    peer: Option<SocketAddr>,
    side: Side,
    state: DriverState,
    /// Set from another thread by [`QuicSever::cut_off`]. No datagram leaves from then on but the
    /// close, whatever QUIC still holds. Held while a datagram is sent.
    cut: Arc<Mutex<bool>>,
}

#[cfg(feature = "test-support")]
thread_local! {
    /// Runs on a server connection's thread right before it hands a datagram to the socket, so a
    /// test can act then.
    pub static BEFORE_SEND: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

/// What one turn of [`Driver::transmit_next`] did.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sent {
    /// A datagram left, and another may follow.
    Datagram,
    /// QUIC has none, the socket has no room, or the connection was cut off.
    Nothing,
    /// The connected socket's local address left with its network.
    Unreachable,
}

/// The gate of [`Driver::cut`]. A panic while it is held leaves a plain flag, still right.
fn lock(cut: &Mutex<bool>) -> MutexGuard<'_, bool> {
    cut.lock().unwrap_or_else(|e| e.into_inner())
}

impl Driver {
    /// Whether the connection was cut off and has not closed yet, so nothing may leave.
    fn silenced(&self) -> bool {
        *lock(&self.cut) && !self.connection.is_closed()
    }

    /// The descriptor that becomes readable when datagrams arrive for this connection.
    fn descriptor(&self) -> RawFd {
        match &self.side {
            Side::Client { socket, .. } => socket.fd(),
            #[cfg(any(test, feature = "core-transport"))]
            Side::Server { bell, .. } => bell.as_raw_fd(),
        }
    }

    fn send(
        &self,
        bytes: &[u8],
        destination: SocketAddr,
        source: Option<std::net::IpAddr>,
    ) -> std::io::Result<()> {
        match &self.side {
            Side::Client { socket, .. } => socket.send(bytes, destination, source),
            #[cfg(any(test, feature = "core-transport"))]
            Side::Server { shared, .. } => {
                #[cfg(feature = "test-support")]
                BEFORE_SEND.with_borrow_mut(|before| before.as_mut().map(|before| before()));
                shared.send(bytes, destination, source)
            }
        }
    }

    /// The descriptor that turns writable once a client's stashed datagram can be sent.
    fn stashed_descriptor(&self) -> Option<RawFd> {
        self.state.stashed.as_ref()?;
        match &self.side {
            Side::Client { socket, .. } => Some(socket.fd()),
            // A poll on the listener's socket keeps it open on Linux, so a widening listener
            // couldn't bind its port while this connection waited. It tries again on a deadline.
            #[cfg(any(test, feature = "core-transport"))]
            Side::Server { .. } => None,
        }
    }

    /// When a server connection tries its stashed datagram again.
    fn stash_deadline(&self) -> Option<Instant> {
        #[cfg(not(any(test, feature = "core-transport")))]
        {
            None
        }
        #[cfg(any(test, feature = "core-transport"))]
        match &self.side {
            Side::Server { .. } if self.state.stashed.is_some() => self.state.retry,
            _ => None,
        }
    }

    /// Takes arrived datagrams, runs expired timers, exchanges endpoint events, records the
    /// connection's events and sends what it has.
    fn pump(&mut self) {
        let now = Instant::now();
        let _ = self.ingest(now);
        self.advance(now);
    }

    /// Like [`Self::pump`] without taking datagrams, so the descriptor stays readable for the
    /// I/O thread's next `receive`.
    fn advance(&mut self, now: Instant) {
        if self
            .connection
            .poll_timeout()
            .is_some_and(|deadline| deadline <= now)
        {
            self.connection.handle_timeout(now);
        }
        self.endpoint_events();
        self.events();
        self.transmit(now);
    }

    /// Records what the connection's events report, such as why it ended.
    fn events(&mut self) {
        while let Some(event) = self.connection.poll() {
            match event {
                Event::Connected => self.state.connected = true,
                Event::ConnectionLost { reason } => {
                    // TLS alerts travel as QUIC crypto errors, 0x100 to 0x1ff.
                    let alert = |code: noq_proto::TransportErrorCode| {
                        let code = u64::from(code);
                        (0x100..0x200)
                            .contains(&code)
                            .then_some((code & 0xff) as u8)
                    };
                    let closed = match &reason {
                        ConnectionError::ConnectionClosed(close) => alert(close.error_code),
                        ConnectionError::TransportError(error) => alert(error.code),
                        _ => None,
                    };
                    self.state.alert = self.state.alert.or(closed);
                    self.state.lost.get_or_insert(match reason {
                        ConnectionError::ApplicationClosed(close)
                            if close.error_code == VarInt::from_u32(REVOKED) =>
                        {
                            CarrierError::Revoked
                        }
                        ConnectionError::ApplicationClosed(_)
                        | ConnectionError::ConnectionClosed(_)
                        | ConnectionError::LocallyClosed => CarrierError::Closed,
                        _ => CarrierError::Failed,
                    });
                }
                Event::Stream(StreamEvent::Finished { id }) => self.state.finished.push(id),
                _ => {}
            }
        }
    }

    /// Takes arrived datagrams. Returns whether any arrived.
    fn ingest(&mut self, now: Instant) -> bool {
        let arrived;
        match &mut self.side {
            Side::Client {
                socket,
                endpoint,
                buffer,
            } => {
                let mut datagrams = Vec::new();
                loop {
                    let received = socket.receive(buffer, |remote, local, bytes| {
                        datagrams.push((remote, local, BytesMut::from(bytes)));
                    });
                    match received {
                        Ok(()) => {}
                        Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                        // The connected socket reports the server's port as closed, as TCP would.
                        Err(error)
                            if error.kind() == ErrorKind::ConnectionRefused
                                && !self.state.connected =>
                        {
                            self.state.lost.get_or_insert(CarrierError::Failed);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                arrived = !datagrams.is_empty();
                for (remote, local, data) in datagrams {
                    // noq-proto reads a close's reason only when its events are polled, and a
                    // later stateless reset replaces it. A server past its draining bound forgets
                    // a connection as soon as it closes, so its reset to this end's next packet
                    // can arrive in the same batch as its close, and the TLS alert of a refusal
                    // would be lost.
                    if self.connection.is_closed() {
                        break;
                    }
                    self.state.transmit.clear();
                    match endpoint.handle(
                        now,
                        FourTuple::new(remote, local),
                        None,
                        data,
                        &mut self.state.transmit,
                    ) {
                        Some(DatagramEvent::ConnectionEvent(handle, event))
                            if handle == self.handle =>
                        {
                            self.connection.handle_event(event);
                        }
                        Some(DatagramEvent::Response(transmit)) => {
                            let _ = socket.send(
                                &self.state.transmit[..transmit.size],
                                transmit.destination,
                                transmit.src_ip,
                            );
                        }
                        _ => {}
                    }
                }
            }
            #[cfg(any(test, feature = "core-transport"))]
            Side::Server { route, bell, .. } => {
                drain_bell(bell);
                let events = route
                    .events
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                arrived = !events.is_empty();
                for event in events {
                    self.connection.handle_event(event);
                }
            }
        }
        arrived
    }

    fn endpoint_events(&mut self) {
        while let Some(event) = self.connection.poll_endpoint_events() {
            let reply = match &mut self.side {
                Side::Client { endpoint, .. } => endpoint.handle_event(self.handle, event),
                #[cfg(any(test, feature = "core-transport"))]
                Side::Server { shared, .. } => {
                    let drained = event.is_drained();
                    let mut server = shared.lock();
                    let reply = server.endpoint.handle_event(self.handle, event);
                    if drained {
                        server.routes.remove(&self.handle);
                    }
                    reply
                }
            };
            if let Some(event) = reply {
                self.connection.handle_event(event);
            }
        }
    }

    /// Sends datagrams until QUIC has none or the socket would block. A connection that was cut
    /// off sends nothing until it closes, and then only its close.
    fn transmit(&mut self, now: Instant) {
        let cut = Arc::clone(&self.cut);
        // Held across the check and the send of each datagram, and only for one, so a cut-off
        // waits for no more than a send already under way and none follows it.
        let sent = loop {
            let sent = self.transmit_next(now, *lock(&cut));
            if sent != Sent::Datagram {
                break sent;
            }
        };
        // Moving the connection sends again, so it happens after the gate is free.
        if sent == Sent::Unreachable {
            let _ = self.rebind(now);
        }
    }

    /// Sends one datagram while the caller holds [`Self::cut`], whose value is `cut`.
    fn transmit_next(&mut self, now: Instant, cut: bool) -> Sent {
        if cut {
            // A datagram built before the cut-off can hold stream data.
            self.state.stashed = None;
            if !self.connection.is_closed() {
                return Sent::Nothing;
            }
        }
        if let Some((destination, source, bytes)) = self.state.stashed.take() {
            return match self.send(&bytes, destination, source) {
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    self.stash(destination, source, bytes, now);
                    Sent::Nothing
                }
                _ => Sent::Datagram,
            };
        }
        self.state.transmit.clear();
        let Some(transmit) = self.connection.poll_transmit(
            now,
            std::num::NonZeroUsize::MIN,
            &mut self.state.transmit,
        ) else {
            return Sent::Nothing;
        };
        let bytes = &self.state.transmit[..transmit.size];
        match self.send(bytes, transmit.destination, transmit.src_ip) {
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                let bytes = bytes.to_vec();
                self.stash(transmit.destination, transmit.src_ip, bytes, now);
                Sent::Nothing
            }
            // The caller moves to a socket the system binds afresh. QUIC retransmits what this
            // send lost.
            Err(error)
                if self.peer.is_some()
                    && matches!(
                        error.kind(),
                        ErrorKind::AddrNotAvailable
                            | ErrorKind::NetworkUnreachable
                            | ErrorKind::HostUnreachable
                            | ErrorKind::NetworkDown
                    ) =>
            {
                Sent::Unreachable
            }
            // A lost datagram is QUIC's to recover.
            _ => Sent::Datagram,
        }
    }

    /// Keeps a datagram the socket had no room for.
    fn stash(
        &mut self,
        destination: SocketAddr,
        source: Option<IpAddr>,
        bytes: Vec<u8>,
        #[cfg_attr(not(any(test, feature = "core-transport")), allow(unused_variables))]
        now: Instant,
    ) {
        self.state.stashed = Some((destination, source, bytes));
        #[cfg(any(test, feature = "core-transport"))]
        {
            self.state.retry = Some(now + STASH_RETRY);
        }
    }

    /// Moves a client to a new UDP socket, as after a switch between networks. The server
    /// validates the new path and the connection continues without a new handshake. Returns
    /// whether the client moved.
    fn rebind(&mut self, now: Instant) -> bool {
        let Some(peer) = self.peer else {
            return false;
        };
        let socket = match &mut self.side {
            Side::Client { socket, .. } => socket,
            #[cfg(any(test, feature = "core-transport"))]
            Side::Server { .. } => return false,
        };
        let Ok(moved) = Udp::client(peer) else {
            return false;
        };
        *socket = moved;
        self.state.stashed = None;
        self.connection.handle_network_change(None, now);
        self.transmit(now);
        true
    }

    /// The local address a client's socket uses.
    fn local_ip(&self) -> Option<std::net::IpAddr> {
        self.local_address().map(|address| address.ip())
    }

    /// The local address and port of a client's socket.
    fn local_address(&self) -> Option<SocketAddr> {
        match &self.side {
            Side::Client { socket, .. } => socket.socket.local_addr().ok(),
            #[cfg(any(test, feature = "core-transport"))]
            Side::Server { .. } => None,
        }
    }

    /// Waits for datagrams, QUIC's next timer or `deadline`, whichever comes first.
    /// The server address a server connection's client reached: the destination its packets
    /// carried, or the listener's own address when it listens at one, at the listener's port.
    /// `None` on a client, or when a listener on every interface learned no destination.
    #[cfg(any(test, feature = "core-transport"))]
    fn destination(&self) -> Option<SocketAddr> {
        let Side::Server { shared, .. } = &self.side else {
            return None;
        };
        let bound = shared.sockets().address;
        let ip = self
            .connection
            .network_path(noq_proto::PathId::ZERO)
            .ok()
            .and_then(|path| path.local_ip())
            .or_else(|| (!bound.ip().is_unspecified()).then(|| bound.ip()))?;
        Some(SocketAddr::new(ip.to_canonical(), bound.port()))
    }

    /// A second handle on a server connection's bell. A client has none.
    #[cfg(any(test, feature = "core-transport"))]
    fn ring(&self) -> Option<UnixStream> {
        match &self.side {
            #[cfg(any(test, feature = "core-transport"))]
            Side::Server { route, .. } => route.ring.try_clone().ok(),
            Side::Client { .. } => None,
        }
    }

    fn wait(&self, deadline: Instant, check_every: Option<Duration>) -> Result<(), QuicError> {
        let now = Instant::now();
        if now >= deadline {
            return Err(QuicError::TimedOut);
        }
        let until = [
            self.connection.poll_timeout(),
            self.stash_deadline(),
            check_every.map(|interval| now + interval),
        ]
        .into_iter()
        .flatten()
        .fold(deadline, Instant::min);
        let mut descriptors = vec![libc::pollfd {
            fd: self.descriptor(),
            events: libc::POLLIN,
            revents: 0,
        }];
        // A stashed datagram waits for the socket to take it, not for the bell.
        if let Some(fd) = self.stashed_descriptor() {
            descriptors.push(libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            });
        }
        let remaining = until.saturating_duration_since(Instant::now());
        let timeout = remaining.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
        // SAFETY: `descriptors` is a live, writable array of `pollfd` for the whole call.
        unsafe {
            libc::poll(
                descriptors.as_mut_ptr(),
                descriptors.len() as libc::nfds_t,
                timeout,
            )
        };
        Ok(())
    }

    fn check(&self) -> Result<(), QuicError> {
        // A client counts its handshake done before the server judged its certificate.
        match self.state.alert {
            // no_application_protocol: another QUIC service, or another major's ALPN.
            Some(120) => return Err(QuicError::Incompatible),
            Some(_) => return Err(QuicError::Refused),
            None => {}
        }
        match self.state.lost {
            Some(CarrierError::Closed | CarrierError::Revoked) => Err(QuicError::Closed),
            Some(_) => Err(QuicError::Transport),
            None => Ok(()),
        }
    }

    /// The certificates the peer presented in the handshake.
    #[cfg(any(test, feature = "core-transport"))]
    fn peer_certificates(&self) -> Option<Vec<rustls::pki_types::CertificateDer<'static>>> {
        self.connection
            .crypto_session()
            .peer_identity()?
            .downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>()
            .ok()
            .map(|certificates| *certificates)
    }
}

impl Drop for Driver {
    /// Closes the connection and sends the close. A server's connection then drains on the
    /// listener's thread, which sends the close again whenever the peer's packets show it was
    /// lost. A connection that was cut off closes with the reason, and what it never sent is gone.
    fn drop(&mut self) {
        let now = Instant::now();
        let gate = Arc::clone(&self.cut);
        // Held from choosing the reason until the close left, so they never disagree with a
        // cut-off on another thread.
        let cut = lock(&gate);
        if !self.connection.is_closed() {
            let code = if *cut { REVOKED } else { 0 };
            self.connection
                .close(now, VarInt::from_u32(code), bytes::Bytes::new());
        }
        let sent = loop {
            let sent = self.transmit_next(now, *cut);
            if sent != Sent::Datagram {
                break sent;
            }
        };
        drop(cut);
        if sent == Sent::Unreachable {
            let _ = self.rebind(now);
        }
        // A connection that already drained told its endpoint here, so it is told only once.
        self.endpoint_events();
        // SAFETY: `drop` runs once, and nothing reads the field after this.
        let connection = unsafe { ManuallyDrop::take(&mut self.connection) };
        match &self.side {
            Side::Client { .. } => drop(connection),
            #[cfg(any(test, feature = "core-transport"))]
            Side::Server { shared, .. } => shared.drain(self.handle, connection, now),
        }
    }
}

/// The L0 stream of a QUIC connection before admission: the pairing exchange and the admission
/// preamble, each wait under a deadline. [`QuicStream::into_carrier`] turns it into the
/// connection's carrier.
pub struct QuicStream {
    driver: Driver,
    l0: Option<StreamId>,
    /// L0 bytes read past the last preamble message, which the carrier reads first.
    read: Vec<u8>,
    /// Set by [`Self::sever`]'s handle. The carrier keeps it.
    severed: Arc<std::sync::atomic::AtomicBool>,
    /// Only for the caller's preamble. It does not travel into the shared Work carrier.
    cancellation: Option<Arc<AtomicBool>>,
}

impl QuicStream {
    fn new(driver: Driver) -> Self {
        Self {
            driver,
            l0: None,
            read: Vec::new(),
            severed: Arc::default(),
            cancellation: None,
        }
    }

    /// A handle that ends this connection's L0 reads and writes, and later its carrier's
    /// receiving. A server connection's bell wakes a read waiting on it.
    #[cfg(any(test, feature = "core-transport"))]
    pub fn sever(&self) -> QuicSever {
        QuicSever {
            severed: Arc::clone(&self.severed),
            cut: Arc::clone(&self.driver.cut),
            ring: self.driver.ring(),
        }
    }

    fn check_severed(&self) -> Result<(), QuicError> {
        if self.severed.load(std::sync::atomic::Ordering::Acquire) {
            Err(QuicError::Closed)
        } else {
            Ok(())
        }
    }

    /// Dials `addresses` in turn until one completes the handshake, then waits for the server's
    /// L0 stream.
    pub fn connect(
        config: ClientConfig,
        addresses: &[SocketAddr],
        deadline: Instant,
        core_verified: &AtomicBool,
    ) -> Result<Self, QuicError> {
        Self::connect_with(config, addresses, &WaitLimit::new(deadline), core_verified)
    }

    pub(crate) fn connect_with(
        config: ClientConfig,
        addresses: &[SocketAddr],
        wait: &WaitLimit,
        core_verified: &AtomicBool,
    ) -> Result<Self, QuicError> {
        let deadline = wait.deadline();
        let mut last = QuicError::Transport;
        for (index, address) in addresses.iter().enumerate() {
            if wait.ended() {
                return Err(QuicError::TimedOut);
            }
            core_verified.store(false, Ordering::Release);
            let until = if index + 1 == addresses.len() {
                deadline
            } else {
                deadline.min(Instant::now() + ADDRESS_LIMIT)
            };
            let Ok(socket) = Udp::client(*address) else {
                continue;
            };
            let mut endpoint = Box::new(Endpoint::new(endpoint_config(), None, true));
            let Ok((handle, connection)) =
                endpoint.connect(Instant::now(), config.clone(), *address, MACHINE_NAME)
            else {
                continue;
            };
            let driver = Driver {
                connection: ManuallyDrop::new(connection),
                handle,
                peer: Some(*address),
                side: Side::Client {
                    socket,
                    endpoint,
                    buffer: vec![0; RECEIVE_BYTES],
                },
                state: DriverState::new(),
                cut: Arc::default(),
            };
            let mut stream = Self::new(driver);
            stream.cancel_preamble_with(wait);
            match stream.open_l0(until) {
                Ok(()) => return Ok(stream),
                // A refusal counts only once this end verified the server: before that, the
                // close may come from another service or a forged packet, so try the next address.
                Err(QuicError::Refused) if core_verified.load(Ordering::Acquire) => {
                    return Err(QuicError::Refused);
                }
                Err(QuicError::Refused) => last = QuicError::Transport,
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    pub(crate) fn cancel_preamble_with(&mut self, wait: &WaitLimit) {
        self.cancellation = wait.cancellation();
    }

    fn check_cancelled(&self) -> Result<(), QuicError> {
        if self
            .cancellation
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            return Err(QuicError::TimedOut);
        }
        Ok(())
    }

    fn wait_before(&self, deadline: Instant) -> Result<(), QuicError> {
        self.check_cancelled()?;
        self.driver.wait(
            deadline,
            self.cancellation.as_ref().map(|_| CANCELLATION_POLL),
        )
    }

    /// The server opens L0 once the handshake completes; the client accepts it when its first
    /// bytes arrive. Those bytes can arrive in the same read as the server's close, so L0 is
    /// taken before the close is reported, and the bytes are still read.
    fn open_l0(&mut self, deadline: Instant) -> Result<(), QuicError> {
        loop {
            self.check_cancelled()?;
            self.driver.pump();
            if self.driver.state.connected {
                let opened = match self.driver.connection.side() {
                    noq_proto::Side::Server => self.driver.connection.streams().open(Dir::Bi),
                    noq_proto::Side::Client => self.driver.connection.streams().accept(Dir::Bi),
                };
                if let Some(id) = opened {
                    let _ = self
                        .driver
                        .connection
                        .send_stream(id)
                        .set_priority(level_priority(Priority::L0));
                    self.l0 = Some(id);
                    return Ok(());
                }
            }
            self.driver.check()?;
            self.wait_before(deadline)?;
        }
    }

    /// Completes a server connection's handshake and opens its L0 stream.
    #[cfg(any(test, feature = "core-transport"))]
    pub fn handshake(&mut self, deadline: Instant) -> Result<(), QuicError> {
        self.open_l0(deadline)
    }

    /// Finishes L0 and waits until the peer acknowledged everything on it, so a final answer
    /// arrives before the connection closes.
    #[cfg(any(test, feature = "core-transport"))]
    pub fn finish(&mut self, deadline: Instant) -> Result<(), QuicError> {
        let id = self.l0()?;
        let _ = self.driver.connection.send_stream(id).finish();
        loop {
            self.driver.pump();
            self.driver.check()?;
            if !self.driver.state.finished.is_empty() {
                return Ok(());
            }
            self.driver.wait(deadline, None)?;
        }
    }

    /// The certificates the peer presented.
    #[cfg(any(test, feature = "core-transport"))]
    pub fn peer_certificates(&self) -> Option<Vec<rustls::pki_types::CertificateDer<'static>>> {
        self.driver.peer_certificates()
    }

    /// The server address a server connection's client reached, when known.
    #[cfg(any(test, feature = "core-transport"))]
    pub fn destination(&self) -> Option<SocketAddr> {
        self.driver.destination()
    }

    fn l0(&self) -> Result<StreamId, QuicError> {
        self.l0.ok_or(QuicError::Transport)
    }

    /// Writes `bytes` on L0 and sends them before `deadline`.
    pub fn send_bytes(&mut self, bytes: &[u8], deadline: Instant) -> Result<(), QuicError> {
        self.send_bytes_before(bytes, deadline, &mut 0)
    }

    /// [`Self::send_bytes`] that writes nothing once `deadline` has passed, reading the clock
    /// again before each write, and counts in `written` the bytes the stream took.
    fn send_bytes_before(
        &mut self,
        mut bytes: &[u8],
        deadline: Instant,
        written: &mut usize,
    ) -> Result<(), QuicError> {
        let id = self.l0()?;
        loop {
            self.check_cancelled()?;
            self.check_severed()?;
            if Instant::now() >= deadline {
                return Err(QuicError::TimedOut);
            }
            match self.driver.connection.send_stream(id).write(bytes) {
                Ok(count) => {
                    *written += count;
                    bytes = &bytes[count..];
                }
                Err(noq_proto::WriteError::Blocked) => {}
                Err(_) => return Err(QuicError::Transport),
            }
            self.driver.pump();
            self.driver.check()?;
            if bytes.is_empty() {
                return Ok(());
            }
            self.wait_before(deadline)?;
        }
    }

    /// Reads exactly `count` L0 bytes before `deadline`. Bytes that arrived before the peer
    /// closed are still read: a peer's final answer is acknowledged as it arrives, so the peer
    /// may close before this end reads it.
    fn receive_exact(&mut self, count: usize, deadline: Instant) -> Result<Vec<u8>, QuicError> {
        let id = self.l0()?;
        loop {
            self.check_cancelled()?;
            self.check_severed()?;
            if self.read.len() >= count {
                let rest = self.read.split_off(count);
                return Ok(std::mem::replace(&mut self.read, rest));
            }
            self.driver.pump();
            let ended = match read_stream(&mut self.driver.connection, id, &mut self.read, count) {
                Ok(ended) => ended,
                Err(error) => {
                    self.driver.check()?;
                    return Err(error);
                }
            };
            if self.read.len() >= count {
                continue;
            }
            self.driver.check()?;
            if ended {
                return Err(QuicError::Closed);
            }
            self.wait_before(deadline)?;
        }
    }

    /// One length-prefixed message of at most `max` bytes, without its prefix.
    pub fn receive_prefixed(
        &mut self,
        max: usize,
        deadline: Instant,
    ) -> Result<Vec<u8>, QuicError> {
        let size = self.receive_exact(4, deadline)?;
        let size = u32::from_be_bytes([size[0], size[1], size[2], size[3]]) as usize;
        if size > max {
            return Err(QuicError::Transport);
        }
        self.receive_exact(size, deadline)
    }

    /// Starts the connection's carrier. Bytes read past the preamble stay first on L0.
    pub fn into_carrier(self) -> QuicCarrier {
        self.into_carrier_with_path(None)
    }
}

impl QuicStream {
    pub fn into_carrier_with_path(self, signal: Option<Box<dyn PathSignal>>) -> QuicCarrier {
        QuicCarrier::new(self, signal)
    }
}

/// Reads `id` into `into` while it has data and `into` is under `limit` bytes. Returns whether
/// the stream ended.
fn read_stream(
    connection: &mut Connection,
    id: StreamId,
    into: &mut Vec<u8>,
    limit: usize,
) -> Result<bool, QuicError> {
    let mut stream = connection.recv_stream(id);
    let mut chunks = match stream.read(true) {
        Ok(chunks) => chunks,
        Err(_) => return Err(QuicError::Transport),
    };
    let mut ended = false;
    while into.len() < limit {
        match chunks.next(limit.saturating_sub(into.len()).max(1)) {
            Ok(Some(chunk)) => into.extend_from_slice(&chunk.bytes),
            Ok(None) => {
                ended = true;
                break;
            }
            Err(noq_proto::ReadError::Blocked) => break,
            Err(_) => {
                let _ = chunks.finalize();
                return Err(QuicError::Transport);
            }
        }
    }
    let _ = chunks.finalize();
    Ok(ended)
}

impl crate::admission::Preamble for QuicStream {
    fn send_frame(
        &mut self,
        frame: &[u8],
        deadline: Instant,
    ) -> Result<(), crate::admission::Unsent> {
        let frame = crate::protocol::admission::prefixed(frame);
        let mut written = 0;
        self.send_bytes_before(&frame, deadline, &mut written)
            .map_err(|_| crate::admission::Unsent {
                error: crate::CoreError::Protocol,
                written: written > 0,
            })
    }

    fn receive(&mut self, max: usize, deadline: Instant) -> Result<Vec<u8>, crate::CoreError> {
        self.receive_prefixed(max, deadline)
            .map_err(|_| crate::CoreError::Protocol)
    }

    /// A service-lane frame is larger than the admission window. Reading a frame that exceeds
    /// the window would wait for bytes the peer cannot send until the window grows.
    fn admitted(&mut self) {
        self.driver
            .connection
            .set_receive_window(VarInt::from_u32(ADMITTED_WINDOW));
    }
}

/// Higher sends first when several levels have data.
fn level_priority(priority: Priority) -> i32 {
    match priority {
        Priority::L0 => 2,
        Priority::L1 => 1,
        Priority::L2 => 0,
    }
}

fn index(priority: Priority) -> usize {
    match priority {
        Priority::L0 => 0,
        Priority::L1 => 1,
        Priority::L2 => 2,
    }
}

const LEVELS: [Priority; 3] = [Priority::L0, Priority::L1, Priority::L2];

/// One level's outgoing stream and the accepted frames not yet written to it.
#[derive(Default)]
struct Outgoing {
    id: Option<StreamId>,
    frames: VecDeque<Vec<u8>>,
    /// Bytes of the first frame already written.
    offset: usize,
    finished: bool,
}

/// One incoming stream: L0, or a peer's L1 or L2 once its level byte arrived.
struct Incoming {
    id: StreamId,
    /// The level, once known.
    level: Option<usize>,
    /// Whether the level byte is still to be read.
    unlabelled: bool,
    reader: FrameReader,
    ended: bool,
    /// The stream turned out to be a data stream and left for [`DataState`].
    data: bool,
}

/// The Transfer data streams of a connection that allows them.
#[derive(Default)]
struct DataState {
    /// The handle of the next stream.
    next: u64,
    /// Streams the peer opened that the table has not taken yet.
    accepted: VecDeque<DataStream>,
    incoming: Vec<DataIncoming>,
    outgoing: Vec<DataOutgoing>,
}

struct DataIncoming {
    handle: DataStream,
    id: StreamId,
    /// Bytes that arrived with the label, read first.
    head: VecDeque<u8>,
    ended: bool,
}

struct DataOutgoing {
    handle: DataStream,
    id: StreamId,
    /// Whether the label byte left.
    labelled: bool,
}

/// Ends a QUIC connection from another thread.
#[cfg(any(test, feature = "core-transport"))]
pub struct QuicSever {
    severed: Arc<std::sync::atomic::AtomicBool>,
    cut: Arc<Mutex<bool>>,
    ring: Option<UnixStream>,
}

#[cfg(any(test, feature = "core-transport"))]
impl QuicSever {
    /// Ends the connection at once, for revocation: once this returns nothing more is received,
    /// and no datagram leaves but the close, which tells the peer why.
    pub fn cut_off(&self) {
        *lock(&self.cut) = true;
        self.sever();
    }

    /// Stops the connection from receiving. What it already holds still leaves.
    pub fn sever(&self) {
        self.severed
            .store(true, std::sync::atomic::Ordering::Release);
        if let Some(bell) = &self.ring {
            ring(bell);
        }
    }
}

pub struct QuicCarrier {
    driver: Driver,
    outgoing: [Outgoing; 3],
    incoming: Vec<Incoming>,
    inbound: VecDeque<RawFrame>,
    inbound_bytes: usize,
    /// Peer streams of other levels this end accepted, so a third is a violation.
    labelled: [bool; 3],
    /// `Some` once Transfer data streams are allowed.
    data: Option<DataState>,
    /// Level streams whose every byte the peer acknowledged after this end finished them.
    finished: usize,
    severed: Arc<std::sync::atomic::AtomicBool>,
    /// Whether this end is the client, which sends every level on L0.
    client: bool,
    /// Set to move a client to a new socket at its next call.
    rebind: Arc<std::sync::atomic::AtomicBool>,
    /// A client's watch on the local address the system prefers for its server.
    path: Option<PathWatch>,
    /// The server's goodbye, held until its L1 and L2 streams ended.
    goodbye: Option<RawFrame>,
    /// Packets sent, so a flush reports progress.
    sent: u64,
    closing: bool,
    violation: Option<CarrierError>,
}

impl QuicCarrier {
    fn new(stream: QuicStream, signal: Option<Box<dyn PathSignal>>) -> Self {
        let QuicStream {
            mut driver,
            l0,
            read,
            severed,
            cancellation: _,
        } = stream;
        // Admission proved the peer, so the connection may now hold frames.
        driver
            .connection
            .set_receive_window(VarInt::from_u32(ADMITTED_WINDOW));
        let mut outgoing: [Outgoing; 3] = Default::default();
        outgoing[0].id = l0;
        let mut reader = FrameReader::default();
        reader.feed(&read);
        let incoming = l0
            .map(|id| Incoming {
                id,
                level: Some(0),
                unlabelled: false,
                reader,
                ended: false,
                data: false,
            })
            .into_iter()
            .collect();
        let client = matches!(driver.side, Side::Client { .. });
        Self {
            client,
            rebind: Arc::default(),
            path: client.then(|| PathWatch::new(Instant::now(), signal)),
            goodbye: None,
            driver,
            outgoing,
            incoming,
            inbound: VecDeque::new(),
            inbound_bytes: 0,
            labelled: [true, false, false],
            data: None,
            finished: 0,
            severed,
            sent: 0,
            closing: false,
            violation: None,
        }
    }

    /// A handle that severs this connection's receiving. A server connection's bell wakes its
    /// thread.
    #[cfg(any(test, feature = "core-transport"))]
    pub fn sever(&self) -> QuicSever {
        QuicSever {
            severed: Arc::clone(&self.severed),
            cut: Arc::clone(&self.driver.cut),
            ring: self.driver.ring(),
        }
    }

    /// A handle that moves this client to a new UDP socket at its next turn, as a network change
    /// does. Ring the link after setting it.
    pub fn rebinder(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.rebind)
    }

    /// Moves a client to a new socket when its rebinder asked, or when the system now prefers
    /// another local address for its server.
    fn rebind_if_needed(&mut self) {
        let now = Instant::now();
        if self.rebind.swap(false, std::sync::atomic::Ordering::AcqRel) {
            let _ = self.driver.rebind(now);
        }
        if let (Some(path), Some(peer)) = (self.path.as_mut(), self.driver.peer) {
            let current = self.driver.local_ip();
            path.follow(now, peer, current, || self.driver.rebind(now));
        }
    }

    /// Replaces how this client learns its preferred local address, and checks at its next call.
    #[cfg(any(test, feature = "core-transport"))]
    pub fn prefer_sources(
        &mut self,
        source: impl Fn(SocketAddr) -> Option<std::net::IpAddr> + Send + 'static,
    ) {
        if let Some(path) = self.path.as_mut() {
            path.set_source(Box::new(source));
        }
    }

    /// The local address and port of a client's socket.
    #[cfg(any(test, feature = "core-transport"))]
    pub fn local_address(&self) -> Option<SocketAddr> {
        self.driver.local_address()
    }

    fn packets_sent(&mut self) -> u64 {
        self.driver.connection.stats().udp_tx.datagrams
    }

    /// Writes accepted frames into their streams until QUIC's buffers are full.
    fn write_streams(&mut self) -> Result<(), CarrierError> {
        for level in LEVELS {
            let outgoing = &mut self.outgoing[index(level)];
            while let Some(front) = outgoing.frames.front() {
                let id = match outgoing.id {
                    Some(id) => id,
                    None => {
                        let Some(id) = self.driver.connection.streams().open(Dir::Uni) else {
                            break;
                        };
                        let mut stream = self.driver.connection.send_stream(id);
                        let _ = stream.set_priority(level_priority(level));
                        if stream.write(&[index(level) as u8]) != Ok(1) {
                            return Err(CarrierError::Failed);
                        }
                        outgoing.id = Some(id);
                        id
                    }
                };
                match self
                    .driver
                    .connection
                    .send_stream(id)
                    .write(&front[outgoing.offset..])
                {
                    Ok(count) => {
                        outgoing.offset += count;
                        if outgoing.offset == front.len() {
                            outgoing.frames.pop_front();
                            outgoing.offset = 0;
                        }
                    }
                    Err(noq_proto::WriteError::Blocked) => break,
                    Err(_) => return Err(CarrierError::Failed),
                }
            }
            if self.closing && outgoing.frames.is_empty() && !outgoing.finished {
                // The server finishes every level, opening any it never used, so the client knows
                // when nothing is left in flight before the goodbye.
                if outgoing.id.is_none() && !self.client {
                    let Some(id) = self.driver.connection.streams().open(Dir::Uni) else {
                        continue;
                    };
                    if self
                        .driver
                        .connection
                        .send_stream(id)
                        .write(&[index(level) as u8])
                        != Ok(1)
                    {
                        return Err(CarrierError::Failed);
                    }
                    outgoing.id = Some(id);
                }
                outgoing.finished = true;
                if let Some(id) = outgoing.id {
                    let _ = self.driver.connection.send_stream(id).finish();
                }
            }
        }
        Ok(())
    }

    /// Whether the server's L1 and L2 streams both ended, so nothing sent before its goodbye is
    /// still in flight.
    fn levels_ended(&self) -> bool {
        [1, 2].iter().all(|level| {
            self.incoming
                .iter()
                .any(|stream| stream.level == Some(*level) && stream.ended)
        })
    }

    fn unflushed(&self) -> usize {
        self.outgoing.iter().map(|level| level.frames.len()).sum()
    }

    /// Accepts the peer's L1 and L2 streams and reads every stream until the inbound bound.
    fn read_streams(&mut self) -> Result<(), CarrierError> {
        while let Some(id) = self.driver.connection.streams().accept(Dir::Uni) {
            self.incoming.push(Incoming {
                id,
                level: None,
                unlabelled: true,
                reader: FrameReader::default(),
                ended: false,
                data: false,
            });
        }
        let mut bytes = Vec::new();
        for stream in &mut self.incoming {
            while !stream.ended && !stream.data && self.inbound_bytes < INBOUND_BYTES {
                bytes.clear();
                let ended = read_stream(
                    &mut self.driver.connection,
                    stream.id,
                    &mut bytes,
                    READ_CHUNK,
                )
                .map_err(|_| CarrierError::Failed)?;
                stream.ended = ended;
                let mut data = bytes.as_slice();
                if stream.unlabelled
                    && let Some((&level, rest)) = data.split_first()
                {
                    // A data stream carries no frames: its bytes wait in QUIC for the table,
                    // which keeps each stream's own back-pressure.
                    if level == DATA_LABEL
                        && let Some(data) = self.data.as_mut()
                    {
                        let handle = DataStream(data.next);
                        data.next += 1;
                        data.incoming.push(DataIncoming {
                            handle,
                            id: stream.id,
                            head: rest.iter().copied().collect(),
                            ended,
                        });
                        data.accepted.push_back(handle);
                        stream.data = true;
                        break;
                    }
                    let level = usize::from(level);
                    if !matches!(level, 1 | 2) || self.labelled[level] {
                        return Err(CarrierError::Decode(
                            crate::protocol::DecodeError::Malformed,
                        ));
                    }
                    self.labelled[level] = true;
                    stream.level = Some(level);
                    stream.unlabelled = false;
                    data = rest;
                }
                stream.reader.feed(data);
                while let Some(frame) = stream.reader.next_frame()? {
                    if self.client && frame.kind == crate::protocol::Kind::Goodbye as u8 {
                        self.goodbye.get_or_insert(frame);
                        continue;
                    }
                    self.inbound_bytes += limits::HEADER_BYTES + frame.body.len();
                    self.inbound.push_back(frame);
                }
                if ended && stream.reader.partial() {
                    return Err(CarrierError::Decode(
                        crate::protocol::DecodeError::Malformed,
                    ));
                }
                if bytes.is_empty() {
                    break;
                }
            }
        }
        self.incoming.retain(|stream| !stream.data);
        Ok(())
    }
}

impl DataStreams for QuicCarrier {
    fn enable(&mut self, limit: usize) {
        let limit = u32::try_from(limit).unwrap_or(u32::MAX);
        // The peer's two level streams and its data streams. Each stream may hold a whole
        // stream window unread, so with a window for L0 and each of them a data stream that
        // its reader leaves full never takes the credit of a level.
        let streams = limit.saturating_add(2);
        self.driver
            .connection
            .set_max_concurrent_streams(Dir::Uni, VarInt::from_u32(streams));
        self.driver.connection.set_receive_window(VarInt::from_u32(
            streams.saturating_add(1).saturating_mul(STREAM_WINDOW),
        ));
        self.data.get_or_insert_default();
    }

    fn accept(&mut self) -> Option<DataStream> {
        self.data.as_mut()?.accepted.pop_front()
    }

    fn read(&mut self, stream: DataStream, into: &mut Vec<u8>, max: usize) -> DataRead {
        let Some(data) = self.data.as_mut() else {
            return DataRead::Abandoned;
        };
        let Some(index) = data.incoming.iter().position(|open| open.handle == stream) else {
            return DataRead::Abandoned;
        };
        let open = &mut data.incoming[index];
        if !open.head.is_empty() {
            let count = open.head.len().min(max);
            into.extend(open.head.drain(..count));
            return DataRead::Bytes;
        }
        let before = into.len();
        let result = if open.ended {
            DataRead::Ended
        } else {
            read_data(&mut self.driver.connection, open.id, into, before + max)
        };
        if into.len() > before {
            // The end is reported by the next call, after these bytes.
            open.ended |= result == DataRead::Ended;
            return if result == DataRead::Abandoned {
                data.incoming.swap_remove(index);
                DataRead::Abandoned
            } else {
                DataRead::Bytes
            };
        }
        if matches!(result, DataRead::Ended | DataRead::Abandoned) {
            data.incoming.swap_remove(index);
        }
        result
    }

    fn open(&mut self) -> Option<DataStream> {
        let data = self.data.as_mut()?;
        if self.closing || self.driver.state.lost.is_some() {
            return None;
        }
        let id = self.driver.connection.streams().open(Dir::Uni)?;
        let _ = self
            .driver
            .connection
            .send_stream(id)
            .set_priority(DATA_PRIORITY);
        let handle = DataStream(data.next);
        data.next += 1;
        data.outgoing.push(DataOutgoing {
            handle,
            id,
            labelled: false,
        });
        Some(handle)
    }

    fn write(&mut self, stream: DataStream, bytes: &[u8]) -> DataWrite {
        let Some(data) = self.data.as_mut() else {
            return DataWrite::Abandoned;
        };
        let Some(index) = data.outgoing.iter().position(|open| open.handle == stream) else {
            return DataWrite::Abandoned;
        };
        let open = &mut data.outgoing[index];
        let mut send = self.driver.connection.send_stream(open.id);
        let written = if open.labelled {
            send.write(bytes)
        } else {
            send.write(&[DATA_LABEL]).map(|_| 0)
        };
        match written {
            Ok(count) => {
                open.labelled = true;
                DataWrite::Wrote(count)
            }
            Err(noq_proto::WriteError::Blocked) => DataWrite::Blocked,
            Err(_) => {
                // The peer stopped the stream. Only a reset closes it for both ends, and
                // until then it holds one of the places the peer allows this end.
                let _ = send.reset(VarInt::from_u32(0));
                data.outgoing.swap_remove(index);
                DataWrite::Abandoned
            }
        }
    }

    fn finish(&mut self, stream: DataStream) {
        let Some(data) = self.data.as_mut() else {
            return;
        };
        if let Some(index) = data.outgoing.iter().position(|open| open.handle == stream) {
            let open = data.outgoing.swap_remove(index);
            let mut send = self.driver.connection.send_stream(open.id);
            // A stream that never carried a byte still tells its reader what it is.
            if !open.labelled {
                let _ = send.write(&[DATA_LABEL]);
            }
            let _ = send.finish();
        }
    }

    fn abandon(&mut self, stream: DataStream) {
        let Some(data) = self.data.as_mut() else {
            return;
        };
        if let Some(index) = data.incoming.iter().position(|open| open.handle == stream) {
            let open = data.incoming.swap_remove(index);
            let _ = self
                .driver
                .connection
                .recv_stream(open.id)
                .stop(VarInt::from_u32(0));
        }
        if let Some(index) = data.outgoing.iter().position(|open| open.handle == stream) {
            let open = data.outgoing.swap_remove(index);
            let _ = self
                .driver
                .connection
                .send_stream(open.id)
                .reset(VarInt::from_u32(0));
        }
        data.accepted.retain(|accepted| *accepted != stream);
    }
}

/// Reads the data stream `id` into `into` until it holds `limit` bytes.
fn read_data(
    connection: &mut Connection,
    id: StreamId,
    into: &mut Vec<u8>,
    limit: usize,
) -> DataRead {
    let mut stream = connection.recv_stream(id);
    let Ok(mut chunks) = stream.read(true) else {
        return DataRead::Abandoned;
    };
    let result = loop {
        let Some(room) = limit.checked_sub(into.len()).filter(|room| *room > 0) else {
            break DataRead::Bytes;
        };
        match chunks.next(room) {
            Ok(Some(chunk)) => into.extend_from_slice(&chunk.bytes),
            Ok(None) => break DataRead::Ended,
            Err(noq_proto::ReadError::Blocked) => break DataRead::Blocked,
            Err(_) => break DataRead::Abandoned,
        }
    };
    let _ = chunks.finalize();
    result
}

/// Stream bytes read at once.
const READ_CHUNK: usize = 64 * 1024;

impl Drop for QuicCarrier {
    fn drop(&mut self) {
        if !self.client {
            // The driver's close can leave after a server aborts a transfer. A packet built
            // before the abort can still hold stream data, so the close must not retry it.
            self.driver.state.stashed = None;
        }
    }
}

impl Carrier for QuicCarrier {
    fn offer(&mut self, frame: &[u8], priority: Priority) -> Result<Offer, CarrierError> {
        if self.closing || self.driver.silenced() {
            return Err(CarrierError::Closed);
        }
        if let Some(error) = self.driver.state.lost {
            return Err(error);
        }
        let level = if self.client { Priority::L0 } else { priority };
        // Each level is full on its own, so a stream that waits on flow control never holds
        // back another.
        if self.outgoing[index(level)].frames.len() > 1 {
            return Ok(Offer::Full);
        }
        self.outgoing[index(level)].frames.push_back(frame.to_vec());
        Ok(Offer::Accepted)
    }

    fn flush(&mut self) -> Result<Flush, CarrierError> {
        if self.driver.silenced() {
            // Nothing leaves any more, so a drain must not wait for it.
            return Err(CarrierError::Closed);
        }
        self.rebind_if_needed();
        // Frames first, so acknowledgements of what `receive` took ride on them.
        self.write_streams()?;
        if self.closing || !self.client {
            // Acknowledgements and credit arrive with datagrams, and a server that stopped
            // receiving still needs them to finish writing. A server's bell is its own, so it
            // rings again for the frames `receive` has not read yet; a client takes datagrams
            // here only once nothing receives.
            let _arrived = self.driver.ingest(Instant::now());
            #[cfg(any(test, feature = "core-transport"))]
            if _arrived && let Side::Server { route, .. } = &self.driver.side {
                ring(&route.ring);
            }
            self.write_streams()?;
        }
        self.driver.advance(Instant::now());
        let sent = self.packets_sent();
        let progressed = sent != self.sent;
        self.sent = sent;
        let opened = self
            .outgoing
            .iter()
            .filter(|level| level.id.is_some())
            .count();
        // Only the levels count: a data stream ends on its own.
        for id in std::mem::take(&mut self.driver.state.finished) {
            if self.outgoing.iter().any(|level| level.id == Some(id)) {
                self.finished += 1;
            }
        }
        let pending = if self.closing {
            self.unflushed() > 0 || self.finished < opened
        } else {
            self.unflushed() > 0
        } || self.driver.state.stashed.is_some();
        if pending && let Some(error) = self.driver.state.lost {
            return Err(error);
        }
        Ok(Flush {
            progressed,
            pending,
        })
    }

    fn receive(&mut self) -> Result<Option<RawFrame>, CarrierError> {
        if self.closing || self.severed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(CarrierError::Closed);
        }
        if let Some(error) = self.violation {
            return Err(error);
        }
        if self.inbound.is_empty() {
            // Datagrams only: acknowledgements, timers and flow-control updates wait for the
            // `flush` that follows every turn, so a frame reaches the caller before any send.
            let _ = self.driver.ingest(Instant::now());
            // A close in the same batch as the last frames counts before a goodbye is released.
            self.driver.events();
            if let Err(error) = self.read_streams() {
                self.violation = Some(error);
            }
        }
        if let Some(frame) = self.inbound.pop_front() {
            self.inbound_bytes -= limits::HEADER_BYTES + frame.body.len();
            return Ok(Some(frame));
        }
        if self.driver.state.lost == Some(CarrierError::Revoked) {
            // A revocation ends the connection whatever goodbye came before it.
            return Err(CarrierError::Revoked);
        }
        // Once the connection is gone nothing more can arrive before the goodbye.
        if self.goodbye.is_some() && (self.levels_ended() || self.driver.state.lost.is_some()) {
            return Ok(self.goodbye.take());
        }
        if let Some(error) = self.violation.or(self.driver.state.lost) {
            return Err(error);
        }
        Ok(None)
    }

    fn bulk_may_retransmit(&self) -> bool {
        // QUIC can pace or retransmit stream bytes after taking every frame from our queue.
        // This transport does not report acknowledgements for ranges of an open stream.
        !self.client
    }

    fn readiness(&self) -> Readiness {
        let descriptor = self.driver.descriptor();
        Readiness {
            read: descriptor,
            write: self.driver.stashed_descriptor(),
            // Acknowledgements arrive on the same descriptor and free QUIC's buffers.
            progress: Some(descriptor),
            deadline: [
                self.driver.connection.poll_timeout(),
                self.driver.stash_deadline(),
                self.path.as_ref().map(PathWatch::deadline),
            ]
            .into_iter()
            .flatten()
            .min(),
            signal: self.path.as_ref().and_then(PathWatch::descriptor),
        }
    }

    fn close(&mut self) {
        self.closing = true;
    }

    fn path_suspect(&mut self) {
        if self.client {
            let _ = self.driver.rebind(Instant::now());
        }
    }

    fn data_streams(&mut self) -> Option<&mut dyn DataStreams> {
        Some(self)
    }
}
