//! The node: owns identity, settings, discovery, the listener, peer connections and
//! all transfers. The desktop UI drives it through the async methods on [`Node`] and
//! observe it through [`Node::subscribe`] and the snapshot getters.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc, watch, Notify, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::config::{NetworkMode, Paths, Settings};
use crate::history::{self, History, HistoryEntry};
use crate::identity::{DeviceId, Identity};
use crate::netif::{reachable_off_thunderbolt, thunderbolt_link_of, IfaceKind, LinkInfo, NetInterface};
use crate::proto::*;
use crate::receiver::{self, BlockError, BlockOutcome, FinalizeError, Incoming};
use crate::sender::{run_stream, OutgoingState, SendShared, WorkQueue};
use crate::tls::{server_name, TlsContext, TlsStream};
use crate::transfer::{scan_sources, validate_manifest, Direction, SourceEntry, TransferInfo, TransferState};
use crate::trust::{TrustStore, TrustedDevice};
use crate::util::{now_unix_ms, RateMeter};

mod control;
mod incoming;
mod outgoing;
mod pairing;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PING_INTERVAL: Duration = Duration::from_millis(1000);
/// No frame for this long on a control connection means the peer is gone (cable pulled).
const PEER_TIMEOUT: Duration = Duration::from_secs(6);
const SIGHTING_TTL: Duration = Duration::from_secs(5);
const PAIRING_TIMEOUT: Duration = Duration::from_secs(120);
/// An unpaired control connection is closed this long after it connected, whatever it
/// sends. A pairing prompt shown for it extends the limit once, by [`PAIRING_TIMEOUT`].
const UNTRUSTED_LIFETIME: Duration = Duration::from_secs(180);
const MAX_PENDING_HANDSHAKES: usize = 16;
/// Concurrent control connections from devices that are not paired.
const MAX_UNTRUSTED_CONTROLS: usize = 8;
/// Concurrent data streams accepted for one incoming transfer.
const MAX_DATA_STREAMS_PER_TRANSFER: usize = MAX_STREAMS as usize;
/// Memory held by offers that are being received or wait for approval, all peers together.
const MAX_PENDING_MANIFEST_BYTES: u64 = 256 << 20;
/// Minimum time between two pairing prompts caused by the same device's `PairRequest`.
const PAIR_PROMPT_COOLDOWN: Duration = Duration::from_secs(30);
/// How long an offer awaiting approval survives a lost control connection, so that the
/// sender's re-offer after a reconnect finds the same prompt.
const APPROVAL_GRACE: Duration = Duration::from_secs(60);
/// After `SenderDone`, how long to wait for data streams to drain with no progress at all
/// before asking for the missing blocks anyway.
const DRAIN_STALL_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_RESEND_ROUNDS: u32 = 3;
const MAX_STREAM_RESTARTS: u32 = 20;

#[derive(Debug, Clone)]
pub enum NodeEvent {
    PeersChanged,
    InterfacesChanged,
    Connected {
        peer: DeviceId,
        name: String,
    },
    Disconnected {
        peer: DeviceId,
        name: String,
    },
    PairingPrompt {
        peer: DeviceId,
        name: String,
        code: String,
        initiated_by_us: bool,
    },
    PairingResult {
        peer: DeviceId,
        name: String,
        ok: bool,
        message: String,
    },
    IncomingOffer {
        transfer: TransferId,
        peer_name: String,
        files: u32,
        bytes: u64,
    },
    TransferUpdated {
        transfer: TransferId,
    },
    TransferFinished {
        transfer: TransferId,
        direction: Direction,
        state: TransferState,
        peer_name: String,
    },
    /// Live progress of a link speed test started with [`Node::speed_test`].
    SpeedTest {
        peer: DeviceId,
        phase: crate::speedtest::SpeedPhase,
        bps: f64,
        progress: f32,
    },
    Notice(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PeerInfo {
    pub id: DeviceId,
    pub name: String,
    pub addrs: Vec<SocketAddr>,
    pub thunderbolt: bool,
    pub last_seen_ms: u64,
    pub trusted: bool,
    pub connected: bool,
    pub iface: Option<String>,
    pub link: Option<LinkInfo>,
}

#[derive(Debug, Clone)]
struct Sighting {
    name: String,
    addrs: Vec<(SocketAddr, bool, u32)>,
    seen: Instant,
}

#[derive(Clone)]
struct ConnHandle {
    conn_id: u64,
    tx: mpsc::Sender<Msg>,
    remote: SocketAddr,
    /// Where the peer accepts new connections (data streams, reconnects).
    dial: Option<SocketAddr>,
    initiator: DeviceId,
    cancel: CancellationToken,
    name: String,
    sas: String,
}

#[derive(Debug, Default, Clone, Copy)]
struct PairState {
    local: Option<bool>,
    remote: Option<bool>,
}

struct OutState {
    state: TransferState,
    done: HashSet<u32>,
    failed: HashMap<u32, String>,
    expected: HashSet<u32>,
    /// Files the receiver asked us to skip (already finished, or failed on its side).
    skipped: HashSet<u32>,
    base_bytes: u64,
    errors: Vec<String>,
    run: Option<(CancellationToken, Arc<SendShared>)>,
    paused_local: bool,
    paused_remote: bool,
    resend_rounds: u32,
    stream_restarts: u32,
    rate: RateMeter,
    finished_ms: u64,
}

impl OutState {
    /// Files the receiver has (skipped as already complete, or confirmed), not counting
    /// failed ones, so `done + failed <= total`.
    fn done_files(&self) -> u32 {
        self.skipped.iter().chain(self.done.iter()).filter(|f| !self.failed.contains_key(f)).count() as u32
    }
}

struct OutTx {
    id: TransferId,
    peer: DeviceId,
    peer_name: Mutex<String>,
    sources: Arc<Vec<SourceEntry>>,
    block_size: u32,
    streams: u8,
    total_bytes: u64,
    started_ms: u64,
    pause_tx: watch::Sender<bool>,
    st: Mutex<OutState>,
    last_addr: Mutex<Option<SocketAddr>>,
}

/// An offer waiting for the user's decision.
struct PendingApproval {
    entries: Vec<Entry>,
    comps: Vec<Vec<String>>,
    block_size: u32,
    _charge: ManifestCharge,
}

struct InState {
    state: TransferState,
    paused_local: bool,
    paused_remote: bool,
    rate: RateMeter,
    /// Set until the user accepts.
    pending: Option<PendingApproval>,
    /// When the control connection was lost while the offer awaited approval.
    orphaned: Option<Instant>,
    /// Times the receiver asked for missing blocks after `SenderDone`.
    resend_rounds: u32,
    finished_ms: u64,
}

impl InState {
    fn new(state: TransferState, pending: Option<PendingApproval>) -> InState {
        InState {
            state,
            paused_local: false,
            paused_remote: false,
            rate: RateMeter::new(),
            pending,
            orphaned: None,
            resend_rounds: 0,
            finished_ms: 0,
        }
    }
}

struct InTx {
    id: TransferId,
    peer: DeviceId,
    peer_name: String,
    total_bytes: u64,
    total_files: u32,
    preview: Vec<String>,
    /// Receiver state, set once when the transfer is accepted (or restored from disk).
    inc: OnceLock<Arc<Mutex<Incoming>>>,
    st: Mutex<InState>,
    /// Data streams currently attached to this transfer.
    active_streams: AtomicUsize,
    /// Signalled whenever a data stream ends.
    stream_ended: Notify,
    /// Cancelled (and replaced) to cut all current data streams.
    streams_cancel: Mutex<CancellationToken>,
    /// Blocks that failed their BLAKE3 check (in transit or on re-read).
    hash_failures: AtomicU64,
    /// A `SenderDone` drain is running.
    draining: AtomicBool,
}

impl InTx {
    fn new(
        id: TransferId,
        peer: DeviceId,
        peer_name: String,
        total_bytes: u64,
        total_files: u32,
        preview: Vec<String>,
        st: InState,
    ) -> InTx {
        InTx {
            id,
            peer,
            peer_name,
            total_bytes,
            total_files,
            preview,
            inc: OnceLock::new(),
            st: Mutex::new(st),
            active_streams: AtomicUsize::new(0),
            stream_ended: Notify::new(),
            streams_cancel: Mutex::new(CancellationToken::new()),
            hash_failures: AtomicU64::new(0),
            draining: AtomicBool::new(false),
        }
    }

    /// End every data stream of this transfer; later streams get a fresh token.
    fn cancel_streams(&self) {
        let old = std::mem::take(&mut *self.streams_cancel.lock().unwrap());
        old.cancel();
    }
}

/// Add `n` to `ctr` unless the result would exceed `max`.
fn bounded_add(ctr: &AtomicUsize, n: usize, max: usize) -> bool {
    let mut cur = ctr.load(Ordering::SeqCst);
    loop {
        let Some(next) = cur.checked_add(n).filter(|v| *v <= max) else { return false };
        match ctr.compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(actual) => cur = actual,
        }
    }
}

fn bounded_add_u64(ctr: &AtomicU64, n: u64, max: u64) -> bool {
    let mut cur = ctr.load(Ordering::SeqCst);
    loop {
        let Some(next) = cur.checked_add(n).filter(|v| *v <= max) else { return false };
        match ctr.compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(actual) => cur = actual,
        }
    }
}

/// Registration of one data stream on an [`InTx`]; dropping it ends the registration.
struct StreamSlot(Arc<InTx>);

impl StreamSlot {
    fn try_new(t: &Arc<InTx>) -> Option<StreamSlot> {
        bounded_add(&t.active_streams, 1, MAX_DATA_STREAMS_PER_TRANSFER).then(|| StreamSlot(t.clone()))
    }
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        self.0.active_streams.fetch_sub(1, Ordering::SeqCst);
        self.0.stream_ended.notify_waiters();
    }
}

/// One slot of a bounded counter (for example unpaired control connections).
struct CountSlot(Arc<AtomicUsize>);

impl CountSlot {
    fn try_new(ctr: &Arc<AtomicUsize>, max: usize) -> Option<CountSlot> {
        bounded_add(ctr, 1, max).then(|| CountSlot(ctr.clone()))
    }
}

impl Drop for CountSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Bytes of manifest memory charged against [`MAX_PENDING_MANIFEST_BYTES`]; released on drop.
struct ManifestCharge {
    ctr: Arc<AtomicU64>,
    bytes: u64,
}

impl ManifestCharge {
    fn new(ctr: &Arc<AtomicU64>) -> ManifestCharge {
        ManifestCharge { ctr: ctr.clone(), bytes: 0 }
    }
    /// Charge `n` more bytes; false (and nothing charged) if that exceeds the global cap.
    fn grow(&mut self, n: u64) -> bool {
        let ok = bounded_add_u64(&self.ctr, n, MAX_PENDING_MANIFEST_BYTES);
        if ok {
            self.bytes += n;
        }
        ok
    }
}

impl Drop for ManifestCharge {
    fn drop(&mut self) {
        self.ctr.fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

/// Approximate memory of a manifest entry.
fn entry_cost(e: &Entry) -> u64 {
    (e.path.len() + std::mem::size_of::<Entry>() + 2 * std::mem::size_of::<String>()) as u64
}

/// Offer being assembled from `Offer` + `OfferEntries` pages.
struct PendingOffer {
    transfer: TransferId,
    total_entries: u32,
    total_bytes: u64,
    block_size: u32,
    resume: bool,
    entries: Vec<Entry>,
    charge: ManifestCharge,
}

// Lock order. Take locks in this order and never the other way round; release every
// std mutex before an `.await`:
//
//   1. `Inner::outgoing` / `Inner::incoming` (transfer maps)
//   2. `OutTx::st` / `InTx::st` (one transfer's state)
//   3. the `Mutex<Incoming>` inside `InTx::inc` (receiver block state)
//
// All other mutexes (`conns`, `trust`, `pairing`, `sightings`, `history`, ...) are leaves:
// nothing else is locked while one of them is held.
//
// Never put `.lock()` in the scrutinee of `if let` / `match` / `while let` when the body
// may lock again: in edition 2021 the guard lives until the end of the whole statement.
// Bind the value with `let` first.
struct Inner {
    ident: Identity,
    tls: TlsContext,
    paths: Paths,
    settings: RwLock<Settings>,
    trust: Mutex<TrustStore>,
    history: Mutex<History>,
    ifaces: Arc<RwLock<Vec<NetInterface>>>,
    sightings: Mutex<HashMap<DeviceId, Sighting>>,
    conns: Mutex<HashMap<DeviceId, ConnHandle>>,
    outgoing: Mutex<HashMap<TransferId, Arc<OutTx>>>,
    incoming: Mutex<HashMap<TransferId, Arc<InTx>>>,
    pairing: Mutex<HashMap<DeviceId, PairState>>,
    events: broadcast::Sender<NodeEvent>,
    cancel: CancellationToken,
    name_shared: Arc<RwLock<String>>,
    mode_shared: Arc<RwLock<NetworkMode>>,
    listen_addr: Mutex<Option<SocketAddr>>,
    next_conn_id: AtomicU64,
    last_reconnect: Mutex<HashMap<DeviceId, Instant>>,
    handshakes: Arc<Semaphore>,
    speedtests: Arc<Semaphore>,
    speedtest_running: std::sync::atomic::AtomicBool,
    untrusted_controls: Arc<AtomicUsize>,
    manifest_bytes: Arc<AtomicU64>,
    /// When a device's `PairRequest` last produced a prompt that has not led to pairing.
    pair_prompts: Mutex<HashMap<DeviceId, Instant>>,
}

/// Options for starting a node.
#[derive(Debug, Clone)]
pub struct NodeOptions {
    pub paths: Paths,
    /// Accept incoming connections.
    pub listen: bool,
    /// Override the TCP port (0 = ephemeral). `None` uses settings.
    pub port: Option<u16>,
    /// Send/receive discovery beacons.
    pub discovery: bool,
    /// Settings override (otherwise loaded from disk).
    pub settings: Option<Settings>,
}

impl NodeOptions {
    pub fn new(paths: Paths) -> NodeOptions {
        NodeOptions { paths, listen: true, port: None, discovery: true, settings: None }
    }
}

#[derive(Clone)]
pub struct Node {
    inner: Arc<Inner>,
}

#[derive(Debug, thiserror::Error)]
pub enum NodeError {
    #[error("{0}")]
    Msg(String),
    /// The chosen destination's volume is too small; the offer stays open for another folder.
    #[error("{0}")]
    InsufficientSpace(String),
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol: {0}")]
    Proto(#[from] ProtoError),
}

fn err<T>(s: impl Into<String>) -> Result<T, NodeError> {
    Err(NodeError::Msg(s.into()))
}

fn os_name() -> String {
    format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)
}

fn unmap(a: SocketAddr) -> SocketAddr {
    match a {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), v6.port()),
            None => a,
        },
        _ => a,
    }
}

/// Is `ip` (with optional IPv6 scope) on an interface allowed by `mode`?
pub fn addr_allowed(ip: &SocketAddr, ifaces: &[NetInterface], mode: NetworkMode) -> bool {
    if mode == NetworkMode::AllInterfaces {
        return true;
    }
    let tb = ifaces.iter().filter(|i| i.kind == IfaceKind::Thunderbolt && i.up);
    match unmap(*ip) {
        SocketAddr::V6(v6) => {
            let lla = (v6.ip().segments()[0] & 0xffc0) == 0xfe80;
            tb.into_iter().any(|i| {
                if lla && v6.scope_id() != 0 {
                    i.scope_index() == v6.scope_id()
                } else {
                    i.addrs.contains(&IpAddr::V6(*v6.ip()))
                }
            })
        }
        SocketAddr::V4(v4) => tb.into_iter().any(|i| {
            i.addrs.contains(&IpAddr::V4(*v4.ip()))
                || i.v4_prefixes.iter().any(|(a, p)| {
                    let m = if *p == 0 { 0 } else { u32::MAX << (32 - *p as u32) };
                    (u32::from(*a) & m) == (u32::from(*v4.ip()) & m)
                })
        }),
    }
}

fn tune_socket(s: &TcpStream, bulk: bool) {
    let _ = s.set_nodelay(!bulk || cfg!(windows));
    let sr = socket2::SockRef::from(s);
    let ka = socket2::TcpKeepalive::new().with_time(Duration::from_secs(5)).with_interval(Duration::from_secs(1));
    #[cfg(any(target_os = "linux", windows))]
    let ka = ka.with_retries(3);
    let _ = sr.set_tcp_keepalive(&ka);
    if bulk && cfg!(windows) {
        // Windows benefits from larger explicit buffers; Linux autotuning is better left alone.
        let _ = sr.set_send_buffer_size(8 << 20);
        let _ = sr.set_recv_buffer_size(8 << 20);
    }
}

impl Node {
    /// Start a node: load identity and settings, bind the listener, start discovery and
    /// background tasks. Must be called inside a Tokio runtime.
    pub async fn start(opts: NodeOptions) -> Result<Node, NodeError> {
        opts.paths.ensure()?;
        let ident = Identity::load_or_create(&opts.paths.identity_dir())?;
        let tls = TlsContext::new(&ident).map_err(|e| NodeError::Msg(format!("TLS setup: {e}")))?;
        let settings = opts.settings.clone().unwrap_or_else(|| Settings::load(&opts.paths)).sanitized();
        let (events, _) = broadcast::channel(1024);
        let inner = Arc::new(Inner {
            trust: Mutex::new(TrustStore::load(opts.paths.trust_file())),
            history: Mutex::new(History::load(opts.paths.history_file(), settings.history_limit)),
            ifaces: Arc::new(RwLock::new(crate::netif::list_interfaces())),
            name_shared: Arc::new(RwLock::new(settings.device_name.clone())),
            mode_shared: Arc::new(RwLock::new(settings.network_mode)),
            settings: RwLock::new(settings.clone()),
            ident,
            tls,
            paths: opts.paths.clone(),
            sightings: Mutex::new(HashMap::new()),
            conns: Mutex::new(HashMap::new()),
            outgoing: Mutex::new(HashMap::new()),
            incoming: Mutex::new(HashMap::new()),
            pairing: Mutex::new(HashMap::new()),
            events,
            cancel: CancellationToken::new(),
            listen_addr: Mutex::new(None),
            next_conn_id: AtomicU64::new(1),
            last_reconnect: Mutex::new(HashMap::new()),
            handshakes: Arc::new(Semaphore::new(MAX_PENDING_HANDSHAKES)),
            speedtests: Arc::new(Semaphore::new(MAX_STREAMS as usize)),
            speedtest_running: std::sync::atomic::AtomicBool::new(false),
            untrusted_controls: Arc::new(AtomicUsize::new(0)),
            manifest_bytes: Arc::new(AtomicU64::new(0)),
            pair_prompts: Mutex::new(HashMap::new()),
        });
        let node = Node { inner };
        node.restore_saved();

        if opts.listen {
            let port = opts.port.unwrap_or(settings.tcp_port);
            let l = bind_listener(port)?;
            *node.inner.listen_addr.lock().unwrap() = Some(l.local_addr()?);
            tracing::info!("listening on {}", l.local_addr()?);
            tokio::spawn(node.clone().accept_loop(l));
        }
        if opts.discovery && settings.discovery {
            let (tx, rx) = mpsc::channel(256);
            let dc = crate::discovery::DiscoveryConfig {
                device_id: node.inner.ident.id,
                name: node.inner.name_shared.clone(),
                tcp_port: node.listen_port().unwrap_or(settings.tcp_port),
                udp_port: settings.discovery_port,
                mode: node.inner.mode_shared.clone(),
            };
            tokio::spawn(crate::discovery::run(dc, node.inner.ifaces.clone(), tx, node.inner.cancel.clone()));
            tokio::spawn(node.clone().sighting_loop(rx));
        }
        tokio::spawn(node.clone().housekeeping_loop());
        Ok(node)
    }

    pub fn shutdown(&self) {
        let conns: Vec<ConnHandle> = self.inner.conns.lock().unwrap().values().cloned().collect();
        for c in conns {
            let _ = c.tx.try_send(Msg::Bye);
        }
        let incs: Vec<Arc<Mutex<Incoming>>> = self.inner.incoming.lock().unwrap().values().filter_map(|t| t.inc.get().cloned()).collect();
        for inc in incs {
            let mut g = inc.lock().unwrap();
            let _ = g.save_state();
            g.close_handles();
        }
        self.inner.cancel.cancel();
    }

    // ---------------------------------------------------------------- getters

    pub fn device_id(&self) -> DeviceId {
        self.inner.ident.id
    }
    pub fn listen_port(&self) -> Option<u16> {
        self.inner.listen_addr.lock().unwrap().map(|a| a.port())
    }
    pub fn subscribe(&self) -> broadcast::Receiver<NodeEvent> {
        self.inner.events.subscribe()
    }
    pub fn settings(&self) -> Settings {
        self.inner.settings.read().unwrap().clone()
    }
    pub fn paths(&self) -> &Paths {
        &self.inner.paths
    }
    pub fn update_settings(&self, s: Settings) -> std::io::Result<()> {
        let s = s.sanitized();
        *self.inner.name_shared.write().unwrap() = s.device_name.clone();
        *self.inner.mode_shared.write().unwrap() = s.network_mode;
        s.save(&self.inner.paths)?;
        *self.inner.settings.write().unwrap() = s;
        Ok(())
    }
    pub fn interfaces(&self) -> Vec<NetInterface> {
        self.inner.ifaces.read().unwrap().clone()
    }
    pub fn trusted_devices(&self) -> Vec<TrustedDevice> {
        self.inner.trust.lock().unwrap().list()
    }
    /// Remove a paired device. Its control connection is closed, its transfers are
    /// interrupted (data streams cut, offers awaiting approval cancelled), and it is
    /// recorded as forgotten so auto-pair never trusts it again; only the pairing-code
    /// flow can (which lifts the block).
    pub fn forget_device(&self, id: &DeviceId) -> bool {
        let r = self.inner.trust.lock().unwrap().forget(id);
        self.inner.pair_prompts.lock().unwrap().remove(id);
        let conn = self.inner.conns.lock().unwrap().remove(id);
        match conn {
            Some(c) => {
                c.cancel.cancel();
                self.peer_gone(id, &c.name, false);
            }
            None => {
                self.interrupt_peer(id, false);
                self.emit(NodeEvent::PeersChanged);
            }
        }
        r
    }
    pub fn history(&self) -> Vec<HistoryEntry> {
        self.inner.history.lock().unwrap().entries().to_vec()
    }
    pub fn clear_history(&self) {
        self.inner.history.lock().unwrap().clear();
    }

    pub fn peers(&self) -> Vec<PeerInfo> {
        let sight = self.inner.sightings.lock().unwrap().clone();
        let conns = self.inner.conns.lock().unwrap().clone();
        let trust = self.inner.trust.lock().unwrap().list();
        let ifaces = self.interfaces();
        let mut ids: Vec<DeviceId> = sight.keys().copied().chain(conns.keys().copied()).collect();
        ids.sort();
        ids.dedup();
        ids.into_iter()
            .map(|id| {
                let s = sight.get(&id);
                let c = conns.get(&id);
                let mut addrs: Vec<(SocketAddr, bool, u32)> = s.map(|s| s.addrs.clone()).unwrap_or_default();
                if let Some(c) = c {
                    let a = c.dial.unwrap_or(c.remote);
                    if !addrs.iter().any(|x| x.0 == a) {
                        let tb = addr_allowed(&a, &ifaces, NetworkMode::ThunderboltOnly);
                        addrs.insert(0, (a, tb, 0));
                    }
                }
                let tb_if = addrs.iter().find(|a| a.1).and_then(|a| {
                    ifaces
                        .iter()
                        .find(|i| (a.2 != 0 && i.index == a.2) || addr_allowed(&a.0, std::slice::from_ref(i), NetworkMode::ThunderboltOnly))
                });
                let name = c
                    .map(|c| c.name.clone())
                    .or_else(|| s.map(|s| s.name.clone()))
                    .or_else(|| trust.iter().find(|t| t.id == id).map(|t| t.name.clone()))
                    .unwrap_or_default();
                PeerInfo {
                    id,
                    name,
                    thunderbolt: addrs.iter().any(|a| a.1),
                    addrs: addrs.iter().map(|a| a.0).collect(),
                    last_seen_ms: now_unix_ms().saturating_sub(s.map(|s| s.seen.elapsed().as_millis() as u64).unwrap_or(0)),
                    trusted: trust.iter().any(|t| t.id == id),
                    connected: c.is_some(),
                    iface: tb_if.map(|i| i.name.clone()),
                    link: tb_if.and_then(|i| i.link.clone()),
                }
            })
            .collect()
    }

    pub fn transfers(&self) -> Vec<TransferInfo> {
        let outs: Vec<Arc<OutTx>> = self.inner.outgoing.lock().unwrap().values().cloned().collect();
        let ins: Vec<Arc<InTx>> = self.inner.incoming.lock().unwrap().values().cloned().collect();
        let mut v: Vec<TransferInfo> = outs.iter().map(|t| self.out_info(t)).collect();
        v.extend(ins.iter().map(|t| self.in_info(t)));
        v.sort_by_key(|t| std::cmp::Reverse(t.started_ms));
        v
    }

    pub fn transfer(&self, id: &TransferId) -> Option<TransferInfo> {
        let out = self.inner.outgoing.lock().unwrap().get(id).cloned();
        if let Some(t) = out {
            return Some(self.out_info(&t));
        }
        let inc = self.inner.incoming.lock().unwrap().get(id).cloned();
        inc.map(|t| self.in_info(&t))
    }

    /// Drop finished transfers from the active list (they remain in history).
    pub fn clear_finished(&self) {
        self.inner.outgoing.lock().unwrap().retain(|_, t| !t.st.lock().unwrap().state.is_finished());
        self.inner.incoming.lock().unwrap().retain(|_, t| !t.st.lock().unwrap().state.is_finished());
    }

    fn out_info(&self, t: &OutTx) -> TransferInfo {
        let s = t.st.lock().unwrap();
        let sent = s.run.as_ref().map(|r| r.1.sent_bytes.load(Ordering::Relaxed)).unwrap_or(0);
        let done = if s.state == TransferState::Completed { t.total_bytes } else { (s.base_bytes + sent).min(t.total_bytes) };
        let current = s.run.as_ref().map(|r| r.1.current.lock().unwrap().clone()).unwrap_or_default();
        let active = matches!(s.state, TransferState::Active);
        let rate = if active { s.rate.rate() } else { 0.0 };
        TransferInfo {
            id: t.id,
            direction: Direction::Outgoing,
            peer: t.peer,
            peer_name: t.peer_name.lock().unwrap().clone(),
            state: s.state.clone(),
            total_files: t.sources.iter().filter(|e| e.entry.is_file()).count() as u32,
            done_files: s.done_files(),
            failed_files: s.failed.len() as u32,
            total_bytes: t.total_bytes,
            done_bytes: done,
            rate,
            eta_secs: if active { crate::util::eta(t.total_bytes - done, rate).map(|d| d.as_secs()) } else { None },
            started_ms: t.started_ms,
            current,
            preview: t.sources.iter().filter(|e| !e.entry.path.contains('/')).take(20).map(|e| e.entry.path.clone()).collect(),
            location: t.sources.first().and_then(|s| s.local.parent()).map(|p| p.display().to_string()).unwrap_or_default(),
            errors: s.errors.clone(),
        }
    }

    fn in_info(&self, t: &InTx) -> TransferInfo {
        let s = t.st.lock().unwrap();
        let inc = t.inc.get().cloned();
        let (done_bytes, done_files, failed_files, location, current, errors) = match inc {
            Some(i) => {
                let g = i.lock().unwrap();
                (g.bytes_done, g.done_files(), g.failed_files(), g.display_location(), g.last_file.clone(), g.errors.clone())
            }
            None => (0, 0, 0, self.settings().download_dir.display().to_string(), String::new(), vec![]),
        };
        let active = matches!(s.state, TransferState::Active);
        let rate = if active { s.rate.rate() } else { 0.0 };
        TransferInfo {
            id: t.id,
            direction: Direction::Incoming,
            peer: t.peer,
            peer_name: t.peer_name.clone(),
            state: s.state.clone(),
            total_files: t.total_files,
            done_files,
            failed_files,
            total_bytes: t.total_bytes,
            done_bytes,
            rate,
            eta_secs: if active { crate::util::eta(t.total_bytes.saturating_sub(done_bytes), rate).map(|d| d.as_secs()) } else { None },
            started_ms: t.inc.get().map(|i| i.lock().unwrap().started_ms).unwrap_or(0),
            current,
            preview: t.preview.clone(),
            location,
            errors,
        }
    }

    fn emit(&self, e: NodeEvent) {
        let _ = self.inner.events.send(e);
    }

    // ----------------------------------------------------------- user controls

    pub async fn pause(&self, id: TransferId) -> Result<(), NodeError> {
        self.set_local_pause(id, true).await
    }
    pub async fn resume(&self, id: TransferId) -> Result<(), NodeError> {
        self.set_local_pause(id, false).await
    }

    async fn set_local_pause(&self, id: TransferId, paused: bool) -> Result<(), NodeError> {
        let msg = if paused { Msg::Pause { transfer: id } } else { Msg::Resume { transfer: id } };
        let out = self.inner.outgoing.lock().unwrap().get(&id).cloned();
        if let Some(t) = out {
            {
                let mut s = t.st.lock().unwrap();
                s.paused_local = paused;
                let p = s.paused_local || s.paused_remote;
                let _ = t.pause_tx.send_replace(p);
                if matches!(s.state, TransferState::Active | TransferState::Paused { .. }) {
                    s.state =
                        if p { TransferState::Paused { local: s.paused_local, remote: s.paused_remote } } else { TransferState::Active };
                }
            }
            self.send_to(&t.peer, msg).await;
            self.emit(NodeEvent::TransferUpdated { transfer: id });
            return Ok(());
        }
        let t = self.inner.incoming.lock().unwrap().get(&id).cloned().ok_or_else(|| NodeError::Msg("unknown transfer".into()))?;
        {
            let mut s = t.st.lock().unwrap();
            s.paused_local = paused;
            if matches!(s.state, TransferState::Active | TransferState::Paused { .. }) {
                let p = s.paused_local || s.paused_remote;
                s.state = if p { TransferState::Paused { local: s.paused_local, remote: s.paused_remote } } else { TransferState::Active };
            }
        }
        self.send_to(&t.peer, msg).await;
        self.emit(NodeEvent::TransferUpdated { transfer: id });
        Ok(())
    }

    fn set_remote_pause(&self, id: &TransferId, peer: &DeviceId, paused: bool) {
        let out = self.inner.outgoing.lock().unwrap().get(id).cloned();
        let inc = self.inner.incoming.lock().unwrap().get(id).cloned();
        if let Some(t) = out {
            if &t.peer != peer {
                return;
            }
            let mut s = t.st.lock().unwrap();
            s.paused_remote = paused;
            let p = s.paused_local || s.paused_remote;
            let _ = t.pause_tx.send_replace(p);
            if matches!(s.state, TransferState::Active | TransferState::Paused { .. }) {
                s.state = if p { TransferState::Paused { local: s.paused_local, remote: s.paused_remote } } else { TransferState::Active };
            }
        } else if let Some(t) = inc {
            if &t.peer != peer {
                return;
            }
            let mut s = t.st.lock().unwrap();
            s.paused_remote = paused;
            if matches!(s.state, TransferState::Active | TransferState::Paused { .. }) {
                let p = s.paused_local || s.paused_remote;
                s.state = if p { TransferState::Paused { local: s.paused_local, remote: s.paused_remote } } else { TransferState::Active };
            }
        }
        self.emit(NodeEvent::TransferUpdated { transfer: *id });
    }

    pub async fn cancel(&self, id: TransferId) -> Result<(), NodeError> {
        let out = self.inner.outgoing.lock().unwrap().get(&id).cloned();
        if let Some(t) = out {
            self.send_to(&t.peer, Msg::Cancel { transfer: id, reason: "cancelled by sender".into() }).await;
            self.finish_outgoing(&id, TransferState::Cancelled);
            return Ok(());
        }
        let t = self.inner.incoming.lock().unwrap().get(&id).cloned().ok_or_else(|| NodeError::Msg("unknown transfer".into()))?;
        self.send_to(&t.peer, Msg::Cancel { transfer: id, reason: "cancelled by receiver".into() }).await;
        self.finish_incoming(&t, TransferState::Cancelled);
        Ok(())
    }

    fn on_remote_cancel(&self, id: &TransferId, peer: &DeviceId, reason: &str) {
        let out = self.inner.outgoing.lock().unwrap().get(id).cloned();
        if let Some(t) = out.filter(|t| &t.peer == peer) {
            t.st.lock().unwrap().errors.push(format!("receiver: {reason}"));
            self.finish_outgoing(id, TransferState::Cancelled);
            self.emit(NodeEvent::Notice(format!("Transfer cancelled by the other device: {reason}")));
            return;
        }
        let t = self.inner.incoming.lock().unwrap().get(id).cloned();
        if let Some(t) = t.filter(|t| &t.peer == peer) {
            self.finish_incoming(&t, TransferState::Cancelled);
            self.emit(NodeEvent::Notice(format!("Transfer cancelled by the other device: {reason}")));
        }
    }

    /// Mark everything with `peer` interrupted after a connection loss: outgoing runs and
    /// incoming data streams are cut, receiver state is saved. Offers awaiting approval are
    /// kept for [`APPROVAL_GRACE`] if `keep_approvals`, otherwise cancelled.
    fn interrupt_peer(&self, peer: &DeviceId, keep_approvals: bool) {
        let outs: Vec<Arc<OutTx>> = self.inner.outgoing.lock().unwrap().values().filter(|t| &t.peer == peer).cloned().collect();
        for t in outs {
            let mut s = t.st.lock().unwrap();
            if !s.state.is_finished() {
                if let Some((c, sh)) = s.run.take() {
                    c.cancel();
                    s.base_bytes += sh.sent_bytes.load(Ordering::Relaxed);
                }
                s.state = TransferState::Interrupted;
                s.paused_remote = false;
            }
        }
        let ins: Vec<Arc<InTx>> = self.inner.incoming.lock().unwrap().values().filter(|t| &t.peer == peer).cloned().collect();
        for t in ins {
            {
                let mut s = t.st.lock().unwrap();
                if s.state.is_finished() {
                    continue;
                }
                if s.state == TransferState::AwaitingApproval {
                    if keep_approvals {
                        s.orphaned.get_or_insert_with(Instant::now);
                        continue;
                    }
                    drop(s);
                    self.finish_incoming(&t, TransferState::Cancelled);
                    continue;
                }
                s.state = TransferState::Interrupted;
                s.paused_remote = false;
            }
            t.cancel_streams();
            if let Some(inc) = t.inc.get() {
                let mut g = inc.lock().unwrap();
                let _ = g.save_state();
                g.close_handles();
            }
        }
    }

    // ------------------------------------------------------------ persistence

    fn restore_saved(&self) {
        let s = self.settings();
        for st in receiver::load_saved(&self.inner.paths.incoming_dir()) {
            let id = st.id;
            match Incoming::restore(st, s.conflict_policy, s.verify_after_write, s.fsync_files, &self.inner.paths.incoming_dir()) {
                Ok(inc) => {
                    let preview = inc.entries.iter().filter(|e| !e.path.contains('/')).take(20).map(|e| e.path.clone()).collect();
                    let t = InTx::new(
                        id,
                        inc.peer,
                        inc.peer_name.clone(),
                        inc.total_bytes,
                        inc.file_count(),
                        preview,
                        InState::new(TransferState::Interrupted, None),
                    );
                    let _ = t.inc.set(Arc::new(Mutex::new(inc)));
                    self.inner.incoming.lock().unwrap().insert(id, Arc::new(t));
                }
                Err(e) => tracing::warn!("discarding saved incoming transfer {id:?}: {e}"),
            }
        }
        let Ok(rd) = std::fs::read_dir(self.inner.paths.outgoing_dir()) else { return };
        for e in rd.flatten() {
            let Ok(b) = std::fs::read(e.path()) else { continue };
            let Ok(st) = serde_json::from_slice::<OutgoingState>(&b) else {
                let _ = std::fs::remove_file(e.path());
                continue;
            };
            let sources: Vec<SourceEntry> = st.sources.into_iter().map(|(entry, local)| SourceEntry { entry, local }).collect();
            let t = self.make_outgoing(st.id, st.peer, sources, st.block_size, st.streams, st.started_ms);
            *t.peer_name.lock().unwrap() = st.peer_name;
            *t.last_addr.lock().unwrap() = st.last_addr;
            t.st.lock().unwrap().state = TransferState::Interrupted;
            self.inner.outgoing.lock().unwrap().insert(st.id, t);
        }
    }
}

/// Free bytes on the volume holding `dir`, or its nearest existing ancestor when `dir`
/// does not exist yet. `None` when the OS cannot say.
pub fn free_space(dir: &std::path::Path) -> Option<u64> {
    fs4::available_space(existing_ancestor(dir)).ok()
}

/// `Ok` when the volume holding `dir` has room for `need` bytes. Unknown free space counts
/// as room, so a filesystem that cannot report it never blocks a transfer.
pub fn check_free_space(dir: &std::path::Path, need: u64) -> Result<(), String> {
    match free_space(dir) {
        Some(free) if free < need => Err(format!("not enough free space in {} for {}", dir.display(), crate::util::fmt_bytes(need))),
        _ => Ok(()),
    }
}

fn existing_ancestor(p: &std::path::Path) -> PathBuf {
    let mut cur = p.to_path_buf();
    loop {
        if cur.exists() {
            return cur;
        }
        if !cur.pop() {
            return PathBuf::from(".");
        }
    }
}

fn outcome_of(s: &TransferState) -> history::Outcome {
    match s {
        TransferState::Completed => history::Outcome::Completed,
        TransferState::Cancelled => history::Outcome::Cancelled,
        TransferState::Rejected(_) => history::Outcome::Rejected,
        TransferState::Interrupted => history::Outcome::Interrupted,
        _ => history::Outcome::Failed,
    }
}

fn offer_transfer_id(m: &Msg) -> Option<TransferId> {
    match m {
        Msg::Offer { transfer, .. } => Some(*transfer),
        _ => None,
    }
}

fn bind_listener(port: u16) -> std::io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let mk = |v6: bool| -> std::io::Result<TcpListener> {
        let s = Socket::new(if v6 { Domain::IPV6 } else { Domain::IPV4 }, Type::STREAM, Some(Protocol::TCP))?;
        if v6 {
            s.set_only_v6(false)?;
        }
        #[cfg(unix)]
        s.set_reuse_address(true)?;
        s.set_nonblocking(true)?;
        let addr: SocketAddr =
            if v6 { (std::net::Ipv6Addr::UNSPECIFIED, port).into() } else { (std::net::Ipv4Addr::UNSPECIFIED, port).into() };
        s.bind(&addr.into())?;
        s.listen(128)?;
        TcpListener::from_std(s.into())
    };
    mk(true).or_else(|e| {
        tracing::warn!("dual-stack listener unavailable ({e}); falling back to IPv4");
        mk(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn test_node() -> (Node, tempfile::TempDir) {
        let home = tempfile::tempdir().unwrap();
        let node = Node::start(NodeOptions {
            paths: Paths::at(home.path()),
            listen: true,
            port: Some(0),
            discovery: false,
            settings: Some(Settings {
                network_mode: NetworkMode::AllInterfaces,
                auto_pair_any_network: true,
                download_dir: home.path().join("downloads"),
                ..Default::default()
            }),
        })
        .await
        .unwrap();
        (node, home)
    }

    #[tokio::test]
    async fn pairing_falls_back_from_failed_ipv6_to_ipv4() {
        let (a, _ha) = test_node().await;
        let (b, _hb) = test_node().await;
        // A bound, non-listening IPv6 socket guarantees a refused route with no port race.
        let dead = socket2::Socket::new(socket2::Domain::IPV6, socket2::Type::STREAM, Some(socket2::Protocol::TCP)).unwrap();
        dead.bind(&"[::1]:0".parse::<SocketAddr>().unwrap().into()).unwrap();
        let dead_addr = dead.local_addr().unwrap().as_socket().unwrap();
        let live = SocketAddr::from(([127, 0, 0, 1], b.listen_port().unwrap()));
        a.inner.sightings.lock().unwrap().insert(
            b.device_id(),
            Sighting { name: "peer".into(), addrs: vec![(dead_addr, false, 0), (live, false, 0)], seen: Instant::now() },
        );
        tokio::time::timeout(Duration::from_secs(10), a.pair(b.device_id())).await.unwrap().unwrap();
        assert_eq!(a.best_addr(&b.device_id()), Some(live));
        assert!(a.is_connected(&b.device_id()));
        a.shutdown();
        b.shutdown();
    }

    #[tokio::test]
    async fn discovery_address_must_match_selected_identity_before_auto_pair() {
        let (a, _ha) = test_node().await;
        let (b, _hb) = test_node().await;
        let wrong_id = DeviceId([99; 32]);
        let addr = SocketAddr::from(([127, 0, 0, 1], b.listen_port().unwrap()));
        a.inner
            .sightings
            .lock()
            .unwrap()
            .insert(wrong_id, Sighting { name: "wrong peer".into(), addrs: vec![(addr, false, 0)], seen: Instant::now() });
        let e = a.pair(wrong_id).await.unwrap_err().to_string();
        assert!(e.contains("different computer"), "{e}");
        assert!(!a.is_trusted(&b.device_id()));
        assert!(!a.is_connected(&b.device_id()));
        a.shutdown();
        b.shutdown();
    }

    #[test]
    fn free_space_check_uses_destination_volume() {
        let dir = tempfile::tempdir().unwrap();
        // A destination that does not exist yet is measured on its nearest existing ancestor.
        let not_yet = dir.path().join("new").join("deeper");
        let free = free_space(&not_yet).expect("free space of temp volume");
        assert!(free > 0);
        assert!(check_free_space(&not_yet, 0).is_ok());
        assert!(check_free_space(&not_yet, free / 2).is_ok());
        let e = check_free_space(&not_yet, u64::MAX).unwrap_err();
        assert!(e.contains("not enough free space"), "{e}");
        assert!(e.contains("deeper"), "message names the chosen folder: {e}");
    }
}
