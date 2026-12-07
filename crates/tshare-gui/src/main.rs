//! thunder-share desktop GUI (egui / eframe), wizard-style.
//!
//! Flow: ① Connect → ② Choose → ③ Review → ④ Transfer → ⑤ Done.
//! Settings, history and the activity list are full-page overlays reached from the top bar.
//!
//! The UI thread never blocks on networking or disk I/O. A background Tokio runtime
//! owns the [`Node`]. The UI reads cheap snapshots (refreshed on node events and at most a
//! few times per second) and sends commands by spawning tasks on that runtime. Results come
//! back through [`Pending`] slots or the [`UiMsg`] channel.
//!
//! Module map: `chrome` (top bar, toasts), `steps/` (wizard pages), `overlays/` (activity,
//! history, settings, speed test),
//! `modals` (pairing, incoming offers, confirmations), `fwcard` (Windows Firewall card and
//! check scheduling), `pickers` (native file dialogs), `debug` (screenshot hook, feature
//! `screenshot`), `theme` (widgets), `util` (formatting and OS helpers).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod chrome;
mod debug;
mod firewall;
mod fwcard;
mod modals;
mod overlays;
mod pending;
mod pickers;
mod steps;
mod theme;
mod util;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use pending::Pending;
use theme::{semibold, Pal, BAD, OK, WARN};
use tshare_core::config::{Paths, Settings, Theme};
use tshare_core::history::HistoryEntry;
use tshare_core::netif::NetInterface;
use tshare_core::trust::TrustedDevice;
use tshare_core::util::fmt_bytes;
use tshare_core::{DeviceId, Direction, Node, NodeEvent, NodeOptions, PeerInfo, TransferId, TransferInfo, TransferState};

fn main() -> eframe::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_env("TSHARE_LOG").unwrap_or_else(|_| "warn,tshare_core=info".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(4).thread_name("tshare-rt").build().expect("runtime");
    let paths = Paths::from_env();
    let node = rt.block_on(Node::start(NodeOptions::new(paths.clone())));
    #[allow(unused_mut)]
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Thunder Share")
            .with_inner_size([980.0, 720.0])
            .with_min_inner_size([720.0, 560.0])
            .with_drag_and_drop(true)
            .with_icon(std::sync::Arc::new(theme::app_icon(256)))
            .with_app_id("thunder-share"),
        ..Default::default()
    };
    // winit 0.30 has no file drag-and-drop on Wayland, only on X11. Prefer XWayland when
    // available so dropping files onto the window works; TSHARE_WAYLAND=1 keeps native Wayland.
    #[cfg(target_os = "linux")]
    if std::env::var_os("TSHARE_WAYLAND").is_none() && std::env::var_os("DISPLAY").is_some() {
        options.event_loop_builder = Some(Box::new(|b| {
            use winit::platform::x11::EventLoopBuilderExtX11;
            b.with_x11();
        }));
    }
    eframe::run_native(
        "Thunder Share",
        options,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx);
            Ok(Box::new(match node {
                Ok(node) => App::new(cc, rt, node),
                Err(e) => App::failed(cc.egui_ctx.clone(), rt, format!("Could not start: {e}")),
            }))
        }),
    )
}

// ------------------------------------------------------------------ state

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum Step {
    Connect,
    Select,
    Review,
    Transfer,
    Done,
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum Overlay {
    None,
    Activity,
    History,
    Settings,
    Speed,
}

/// State of the link speed test page.
struct SpeedUi {
    peer: DeviceId,
    seconds: u32,
    phase: Option<tshare_core::speedtest::SpeedPhase>,
    bps: f64,
    progress: f32,
    up_hist: VecDeque<f32>,
    down_hist: VecDeque<f32>,
    result: Option<tshare_core::speedtest::SpeedTestResult>,
    error: Option<String>,
    /// The running test, if any.
    job: Option<Pending<Result<tshare_core::speedtest::SpeedTestResult, String>>>,
}

impl SpeedUi {
    fn running(&self) -> bool {
        self.job.is_some()
    }
}

struct Toast {
    id: u64,
    text: String,
    color: Color32,
    at: Instant,
}

impl Toast {
    /// Errors stay until dismissed so they can be read and copied.
    fn sticky(&self) -> bool {
        self.color == BAD
    }
}

struct PairPrompt {
    peer: DeviceId,
    name: String,
    code: String,
    answered: bool,
}

/// Size of the current selection, computed off the UI thread.
#[derive(Default, Clone)]
struct SelStats {
    files: u64,
    bytes: u64,
    ready: bool,
    error: Option<String>,
    /// Top-level selected paths that are folders.
    dirs: HashSet<PathBuf>,
}

/// Which save produced a [`UiMsg::SettingsSaved`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SaveKind {
    /// "Save changes" on the Settings page.
    Page,
    /// The light/dark button in the top bar.
    Theme,
}

/// Results of fire-and-forget background work.
enum UiMsg {
    Toast(String, Color32),
    SettingsSaved(Result<Settings, String>, SaveKind),
    History(Vec<HistoryEntry>),
    Trusted(Vec<TrustedDevice>),
    Picked(pickers::Picked),
    FreeSpace(PathBuf, Option<u64>),
}

/// An in-app confirmation for a destructive action.
#[derive(Clone, Debug, PartialEq)]
enum Confirm {
    ClearHistory,
    Forget(DeviceId, String),
}

struct App {
    rt: tokio::runtime::Runtime,
    node: Option<Node>,
    fatal: Option<String>,
    ctx: egui::Context,
    events: Option<tokio::sync::broadcast::Receiver<NodeEvent>>,
    tx: mpsc::Sender<UiMsg>,
    rx: mpsc::Receiver<UiMsg>,
    step: Step,
    overlay: Overlay,
    peer: Option<DeviceId>,
    selection: Vec<PathBuf>,
    sel_stats: SelStats,
    sel_job: Option<Pending<SelStats>>,
    active: Option<TransferId>,
    /// Incoming transfers already shown (or announced) once, so they never re-take the wizard.
    taken_over: HashSet<TransferId>,
    speed: Option<SpeedUi>,
    /// Pending `send` started from the Review step.
    sending: Option<Pending<Result<TransferId, String>>>,
    toasts: Vec<Toast>,
    next_toast: u64,
    pairing: Vec<PairPrompt>,
    /// Incoming transfers awaiting approval, oldest first (derived from the transfer list).
    offers: Vec<TransferId>,
    /// Offers the user postponed with Esc / "Later"; they stay answerable from Activity.
    offers_later: HashSet<TransferId>,
    /// Offers answered here whose new state has not shown up in the snapshot yet.
    offers_decided: HashSet<TransferId>,
    /// Offers already announced with a system notification.
    offers_seen: HashSet<TransferId>,
    confirm: Option<Confirm>,
    /// Settings as last saved; these are the ones in effect.
    saved: Settings,
    /// Settings page edits; applied only by "Save changes".
    settings_edit: Settings,
    settings_saving: bool,
    /// Width the top bar's right-hand buttons took last frame, so the stepper can fit beside them.
    top_right_w: f32,
    speed_hist: HashMap<TransferId, VecDeque<f32>>,
    last_sample: Instant,
    peers: Vec<PeerInfo>,
    transfers: Vec<TransferInfo>,
    snapshot_dirty: bool,
    last_refresh: Instant,
    ifaces: Vec<NetInterface>,
    last_iface_refresh: Instant,
    history: Vec<HistoryEntry>,
    history_at: Option<Instant>,
    trusted: Vec<TrustedDevice>,
    trusted_at: Option<Instant>,
    /// Free space of the saved download folder: (folder, bytes, when). Refreshed off the UI thread.
    free_space: Option<(PathBuf, Option<u64>, Instant)>,
    free_space_busy: bool,
    theme_applied: Option<Theme>,
    icon_sent: bool,
    fw: fwcard::FwState,
    fw_ports: (u16, u16),
    pair_pending: Option<(DeviceId, Pending<Result<(), String>>)>,
    pair_error: Option<String>,
    pick_request: Option<pickers::Purpose>,
    picker_open: bool,
    focused: bool,
    focus_gained: bool,
    minimized: bool,
    #[cfg(feature = "screenshot")]
    shot: debug::Shot,
}

/// True when an incoming transfer may take over the wizard: the user is not in the middle
/// of anything (no overlay, no files chosen, nothing being sent or shown).
fn wizard_idle(step: Step, overlay: Overlay, has_selection: bool, active: bool, sending: bool) -> bool {
    overlay == Overlay::None && !active && !sending && !has_selection && matches!(step, Step::Connect | Step::Select)
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, rt: tokio::runtime::Runtime, node: Node) -> App {
        let ctx = cc.egui_ctx.clone();
        let mut ev = node.subscribe();
        let events = node.subscribe();
        let wake = ctx.clone();
        rt.spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                match ev.recv().await {
                    // Progress events can arrive hundreds of times per second; coalesce them.
                    Ok(NodeEvent::TransferUpdated { .. } | NodeEvent::SpeedTest { .. }) => {
                        wake.request_repaint_after(Duration::from_millis(50))
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => wake.request_repaint(),
                    Err(RecvError::Closed) => break,
                }
            }
        });
        let s = node.settings();
        App {
            fw_ports: (node.listen_port().unwrap_or(s.tcp_port), s.discovery_port),
            settings_edit: s.clone(),
            saved: s,
            node: Some(node),
            events: Some(events),
            ..App::failed(ctx, rt, String::new())
        }
    }

    fn failed(ctx: egui::Context, rt: tokio::runtime::Runtime, msg: String) -> App {
        let (tx, rx) = mpsc::channel();
        App {
            rt,
            node: None,
            fatal: if msg.is_empty() { None } else { Some(msg) },
            ctx,
            events: None,
            tx,
            rx,
            step: Step::Connect,
            overlay: Overlay::None,
            peer: None,
            selection: vec![],
            sel_stats: SelStats { ready: true, ..Default::default() },
            sel_job: None,
            active: None,
            taken_over: HashSet::new(),
            sending: None,
            speed: None,
            toasts: vec![],
            next_toast: 0,
            pairing: vec![],
            offers: vec![],
            offers_later: HashSet::new(),
            offers_decided: HashSet::new(),
            offers_seen: HashSet::new(),
            confirm: None,
            saved: Settings::default(),
            settings_edit: Settings::default(),
            settings_saving: false,
            top_right_w: 260.0,
            speed_hist: HashMap::new(),
            last_sample: Instant::now(),
            peers: vec![],
            transfers: vec![],
            snapshot_dirty: true,
            last_refresh: Instant::now(),
            ifaces: vec![],
            last_iface_refresh: Instant::now() - Duration::from_secs(10),
            history: vec![],
            history_at: None,
            trusted: vec![],
            trusted_at: None,
            free_space: None,
            free_space_busy: false,
            theme_applied: None,
            icon_sent: false,
            fw: fwcard::FwState::default(),
            fw_ports: (Settings::default().tcp_port, Settings::default().discovery_port),
            pair_pending: None,
            pair_error: None,
            pick_request: None,
            picker_open: false,
            focused: true,
            focus_gained: false,
            minimized: false,
            #[cfg(feature = "screenshot")]
            shot: debug::Shot::from_env(),
        }
    }

    fn pending<T>(&self) -> Pending<T> {
        Pending::new(Some(self.ctx.clone()))
    }

    /// Send a message to the UI thread from background work and wake the UI.
    fn sender(&self) -> impl Fn(UiMsg) + Send + 'static {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        move |m| {
            let _ = tx.send(m);
            ctx.request_repaint();
        }
    }

    fn start_pairing(&mut self, peer: DeviceId) {
        if self.pair_pending.is_some() {
            return;
        }
        let Some(node) = self.node.clone() else { return };
        self.select_peer(peer);
        self.pair_error = None;
        let slot = self.pending();
        self.pair_pending = Some((peer, slot.clone()));
        self.rt.spawn(async move {
            slot.set(node.pair(peer).await.map_err(|e| e.to_string()));
        });
    }

    /// Change the selected computer. A pairing error belongs to the previous choice.
    fn select_peer(&mut self, id: DeviceId) {
        if self.peer != Some(id) {
            self.pair_error = None;
        }
        self.peer = Some(id);
    }

    fn peer_info(&self) -> Option<&PeerInfo> {
        self.peer.and_then(|id| self.peers.iter().find(|p| p.id == id))
    }

    fn peer_paired(&self) -> bool {
        self.peer_info().is_some_and(|p| p.trusted)
    }

    fn toast(&mut self, text: impl Into<String>, color: Color32) {
        let text = text.into();
        // The same message twice in a row (e.g. repeated errors) is shown once.
        if let Some(t) = self.toasts.iter_mut().find(|t| t.text == text) {
            t.at = Instant::now();
            return;
        }
        self.next_toast += 1;
        self.toasts.push(Toast { id: self.next_toast, text, color, at: Instant::now() });
        while self.toasts.len() > 5 {
            let i = self.toasts.iter().position(|t| !t.sticky()).unwrap_or(0);
            self.toasts.remove(i);
        }
    }

    /// Run an async action on the node; errors become toasts.
    fn act<F, Fut>(&self, label: &'static str, f: F)
    where
        F: FnOnce(Node) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<String, String>> + Send + 'static,
    {
        let Some(node) = self.node.clone() else { return };
        let send = self.sender();
        self.rt.spawn(async move {
            match f(node).await {
                Ok(m) if m.is_empty() => {}
                Ok(m) => send(UiMsg::Toast(m, OK)),
                Err(e) => send(UiMsg::Toast(format!("{label}: {e}"), BAD)),
            }
        });
    }

    /// Run blocking node work (disk I/O) on the runtime's blocking pool.
    fn blocking<F>(&self, f: F)
    where
        F: FnOnce(Node) -> Option<UiMsg> + Send + 'static,
    {
        let Some(node) = self.node.clone() else { return };
        let send = self.sender();
        self.rt.spawn_blocking(move || {
            if let Some(m) = f(node) {
                send(m);
            }
        });
    }

    /// Save settings off the UI thread; the result arrives as [`UiMsg::SettingsSaved`].
    fn save_settings(&mut self, s: Settings, kind: SaveKind) {
        if kind == SaveKind::Page {
            self.settings_saving = true;
        }
        self.blocking(move |n| Some(UiMsg::SettingsSaved(n.update_settings(s).map(|()| n.settings()).map_err(|e| e.to_string()), kind)));
    }

    fn notify(&self, title: &str, body: &str) {
        if !self.saved.notifications {
            return;
        }
        #[cfg(feature = "notifications")]
        {
            let (t, b) = (title.to_string(), body.to_string());
            std::thread::spawn(move || {
                let _ = notify_rust::Notification::new().summary(&t).body(&b).appname("Thunder Share").show();
            });
        }
        #[cfg(not(feature = "notifications"))]
        let _ = (title, body);
    }

    fn pump_events(&mut self) {
        let mut evs = vec![];
        if let Some(rx) = self.events.as_mut() {
            loop {
                match rx.try_recv() {
                    Ok(e) => evs.push(e),
                    // Lost events are recovered from the next snapshot (offers, transfers, peers).
                    Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        }
        if !evs.is_empty() {
            self.snapshot_dirty = true;
        }
        for e in evs {
            match e {
                NodeEvent::PairingPrompt { peer, name, code, .. } => {
                    self.pairing.retain(|p| p.peer != peer);
                    self.pairing.push(PairPrompt { peer, name: name.clone(), code, answered: false });
                    self.notify("Pairing request", &format!("{name} wants to pair"));
                }
                NodeEvent::PairingResult { peer, name, ok, message } => {
                    self.pairing.retain(|p| p.peer != peer);
                    self.trusted_at = None;
                    if self.peer == Some(peer) {
                        self.pair_error = if ok { None } else { Some(format!("Pairing with {name} failed: {message}")) };
                    }
                    if ok {
                        self.toast(format!("Paired with {name}"), OK);
                    } else {
                        self.toast(format!("Pairing with {name} failed: {message}"), BAD);
                        self.fw.force = true;
                    }
                }
                NodeEvent::TransferFinished { direction, state, peer_name, transfer } => {
                    self.history_at = None;
                    let what = if direction == Direction::Outgoing { "to" } else { "from" };
                    let msg = format!("Transfer {what} {peer_name}: {}", state.label());
                    self.notify("Thunder Share", &msg);
                    if self.active != Some(transfer) {
                        self.toast(msg, if state == TransferState::Completed { OK } else { WARN });
                    }
                }
                NodeEvent::PeersChanged => self.trusted_at = None,
                NodeEvent::Disconnected { name, .. } => self.toast(format!("{name} disconnected"), WARN),
                NodeEvent::SpeedTest { peer, phase, bps, progress } => {
                    if let Some(sp) = self.speed.as_mut().filter(|sp| sp.peer == peer) {
                        use tshare_core::speedtest::SpeedPhase;
                        sp.phase = Some(phase);
                        sp.bps = bps;
                        sp.progress = progress;
                        let h = match phase {
                            SpeedPhase::Upload => Some(&mut sp.up_hist),
                            SpeedPhase::Download => Some(&mut sp.down_hist),
                            _ => None,
                        };
                        if let Some(h) = h {
                            h.push_back(bps as f32);
                        }
                    }
                }
                NodeEvent::Notice(n) => self.toast(n, WARN),
                _ => {}
            }
        }
        let msgs: Vec<UiMsg> = self.rx.try_iter().collect();
        for m in msgs {
            self.handle_msg(m);
        }
        if let Some(sp) = self.speed.as_mut() {
            if let Some(r) = sp.job.as_ref().and_then(|j| j.take()) {
                sp.job = None;
                match r {
                    Ok(res) => sp.result = Some(res),
                    Err(e) => sp.error = Some(e),
                }
            }
        }
        if let Some(stats) = self.sel_job.as_ref().and_then(|j| j.take()) {
            self.sel_job = None;
            self.sel_stats = stats;
        }
        self.firewall_result();
        if let Some(result) = self.pair_pending.as_ref().and_then(|(_, s)| s.take()) {
            self.pair_pending = None;
            match result {
                Ok(()) => self.pair_error = None,
                Err(e) => {
                    self.pair_error = Some(e);
                    self.fw.force = true;
                }
            }
        }
        // Result of a send started from the Review step.
        if let Some(r) = self.sending.as_ref().and_then(|s| s.take()) {
            self.sending = None;
            match r {
                Ok(id) if self.step == Step::Review => {
                    // Still on Review: the transfer page replaces it (under any open overlay).
                    self.active = Some(id);
                    self.step = Step::Transfer;
                    if self.overlay != Overlay::None {
                        self.toast(format!("Sending to {}", self.peer_name()), OK);
                    }
                }
                Ok(_) => {
                    // The user moved on; do not pull them back. The transfer is in Activity.
                    self.selection.clear();
                    self.recompute_stats();
                    self.toast(format!("Sending to {}. Follow the progress in Activity (⬆⬇).", self.peer_name()), OK);
                }
                Err(e) => self.toast(format!("Could not send: {e}"), BAD),
            }
        }
    }

    fn handle_msg(&mut self, m: UiMsg) {
        match m {
            UiMsg::Toast(t, c) => self.toast(t, c),
            UiMsg::SettingsSaved(r, kind) => {
                if kind == SaveKind::Page {
                    self.settings_saving = false;
                }
                match r {
                    Ok(s) => {
                        let hidden_changed = s.include_hidden != self.saved.include_hidden;
                        if kind == SaveKind::Page {
                            self.settings_edit = s.clone();
                            self.saved = s;
                            self.toast("Settings saved", OK);
                        } else {
                            self.saved.theme = s.theme;
                        }
                        self.free_space = None;
                        if hidden_changed && !self.selection.is_empty() {
                            self.recompute_stats();
                        }
                    }
                    Err(e) => self.toast(format!("Cannot save settings: {e}"), BAD),
                }
            }
            UiMsg::History(h) => {
                self.history = h;
                self.history_at = Some(Instant::now());
            }
            UiMsg::Trusted(t) => {
                self.trusted = t;
                self.trusted_at = Some(Instant::now());
            }
            UiMsg::Picked(p) => self.picked(p),
            UiMsg::FreeSpace(dir, bytes) => {
                self.free_space_busy = false;
                self.free_space = Some((dir, bytes, Instant::now()));
            }
        }
    }

    fn refresh(&mut self) {
        let Some(node) = self.node.clone() else { return };
        if self.snapshot_dirty || self.last_refresh.elapsed() >= Duration::from_millis(250) {
            self.peers = node.peers();
            self.transfers = node.transfers();
            self.snapshot_dirty = false;
            self.last_refresh = Instant::now();
        }
        if self.last_iface_refresh.elapsed() > Duration::from_secs(1) {
            self.ifaces = node.interfaces();
            self.last_iface_refresh = Instant::now();
        }
        let stale = |at: Option<Instant>| at.is_none_or(|t| t.elapsed() > Duration::from_secs(2));
        if (self.overlay == Overlay::History || self.step == Step::Done) && stale(self.history_at) {
            self.history = node.history();
            self.history_at = Some(Instant::now());
        }
        if self.overlay == Overlay::Settings && stale(self.trusted_at) {
            self.trusted = node.trusted_devices();
            self.trusted_at = Some(Instant::now());
        }
        if self.last_sample.elapsed() >= Duration::from_millis(500) {
            self.last_sample = Instant::now();
            for t in &self.transfers {
                if matches!(t.state, TransferState::Active | TransferState::Paused { .. }) {
                    let h = self.speed_hist.entry(t.id).or_default();
                    h.push_back(t.rate as f32);
                    if h.len() > 120 {
                        h.pop_front();
                    }
                }
            }
        }
        self.sync_offers();
        // An incoming transfer that starts while the wizard is idle takes it over, once.
        let incoming: Vec<(TransferId, String)> = self
            .transfers
            .iter()
            .filter(|t| t.direction == Direction::Incoming && matches!(t.state, TransferState::Active))
            .map(|t| (t.id, t.peer_name.clone()))
            .collect();
        for (id, name) in incoming {
            if self.taken_over.insert(id) {
                self.show_incoming(id, &name);
            }
        }
        // Follow the active transfer to the Done screen.
        if self.step == Step::Transfer {
            match self.active.and_then(|id| self.transfers.iter().find(|t| t.id == id)) {
                Some(t) if t.state.is_finished() => self.step = Step::Done,
                None => self.step = Step::Connect,
                _ => {}
            }
        }
    }

    /// Show an incoming transfer: take over the wizard when idle, otherwise just announce it.
    fn show_incoming(&mut self, id: TransferId, peer_name: &str) {
        self.taken_over.insert(id);
        if wizard_idle(self.step, self.overlay, !self.selection.is_empty(), self.active.is_some(), self.sending.is_some()) {
            self.active = Some(id);
            self.step = Step::Transfer;
        } else if self.active != Some(id) {
            self.toast(format!("Receiving files from {peer_name}. Follow the progress in Activity (⬆⬇)."), OK);
        }
    }

    /// Rebuild the queue of offers awaiting approval from the transfer snapshot, so an offer
    /// is never lost when the event channel lags.
    fn sync_offers(&mut self) {
        let awaiting: Vec<(TransferId, String, u32, u64)> = self
            .transfers
            .iter()
            .filter(|t| t.direction == Direction::Incoming && t.state == TransferState::AwaitingApproval)
            .map(|t| (t.id, t.peer_name.clone(), t.total_files, t.total_bytes))
            .collect();
        self.offers.retain(|id| awaiting.iter().any(|a| a.0 == *id));
        for (id, name, files, bytes) in awaiting {
            if !self.offers.contains(&id) {
                self.offers.push(id);
            }
            if self.offers_seen.insert(id) {
                self.notify("Incoming files", &format!("{name} wants to send {files} file(s), {}", fmt_bytes(bytes)));
            }
        }
        let offers = &self.offers;
        self.offers_later.retain(|id| offers.contains(id));
        self.offers_decided.retain(|id| offers.contains(id));
    }

    fn apply_theme(&mut self, ctx: &egui::Context) {
        // Settings page edits preview live there; everywhere else the saved theme applies.
        let t = if self.overlay == Overlay::Settings { self.settings_edit.theme } else { self.saved.theme };
        if self.theme_applied == Some(t) {
            return;
        }
        ctx.set_theme(match t {
            Theme::System => egui::ThemePreference::System,
            Theme::Light => egui::ThemePreference::Light,
            Theme::Dark => egui::ThemePreference::Dark,
        });
        self.theme_applied = Some(t);
    }

    fn recompute_stats(&mut self) {
        if self.selection.is_empty() {
            self.sel_job = None;
            self.sel_stats = SelStats { ready: true, ..Default::default() };
            return;
        }
        self.sel_stats = SelStats::default();
        let job = self.pending();
        self.sel_job = Some(job.clone());
        let paths = self.selection.clone();
        let hidden = self.saved.include_hidden;
        std::thread::spawn(move || {
            let mut s = SelStats { ready: true, ..Default::default() };
            s.dirs = paths.iter().filter(|p| p.is_dir()).cloned().collect();
            match tshare_core::transfer::scan_sources(&paths, hidden) {
                Ok((entries, _)) => {
                    s.files = entries.iter().filter(|e| e.entry.is_file()).count() as u64;
                    s.bytes = entries.iter().map(|e| e.entry.size()).sum();
                }
                Err(e) => s.error = Some(e.to_string()),
            }
            job.set(s);
        });
    }

    /// Add files or folders (from a drop or a picker) to the selection.
    fn add_files(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if self.sending.is_some() {
            self.toast("The transfer is starting. Add more files after it has started.", WARN);
            return;
        }
        util::merge_unique(&mut self.selection, paths);
        self.recompute_stats();
        if self.peer_paired() {
            self.overlay = Overlay::None;
            self.active = None;
            self.step = Step::Review;
        } else {
            self.overlay = Overlay::None;
            self.active = None;
            self.step = Step::Connect;
            let n = self.selection.len();
            self.toast(format!("{n} item(s) ready to send. Choose a paired computer to continue."), WARN);
        }
    }

    fn handle_drops(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        self.add_files(dropped);
    }

    fn start_send(&mut self) {
        let (Some(peer), Some(node)) = (self.peer, self.node.clone()) else { return };
        if self.sending.is_some() {
            return;
        }
        let paths = self.selection.clone();
        let slot = self.pending();
        self.sending = Some(slot.clone());
        self.rt.spawn(async move {
            slot.set(node.send(peer, paths).await.map_err(|e| e.to_string()));
        });
    }

    fn reset_wizard(&mut self, keep_peer: bool) {
        self.selection.clear();
        self.recompute_stats();
        self.active = None;
        if !keep_peer {
            self.peer = None;
            self.pair_error = None;
        }
        self.step = if keep_peer && self.peer.is_some() { Step::Select } else { Step::Connect };
    }

    /// Leave the Transfer page without losing the wizard's selection.
    fn leave_transfer_page(&mut self) {
        self.active = None;
        self.step = match (self.peer.is_some(), self.selection.is_empty()) {
            (true, false) => Step::Review,
            (true, true) => Step::Select,
            (false, _) => Step::Connect,
        };
    }

    /// Open or close an overlay from the top bar or a back link.
    fn set_overlay(&mut self, o: Overlay) {
        if self.overlay == Overlay::Settings && o != Overlay::Settings && self.settings_edit != self.saved {
            self.toast("Settings changes are not saved yet. Open Settings to save or discard them.", WARN);
        }
        self.overlay = o;
    }

    fn toggle_overlay(&mut self, o: Overlay) {
        self.set_overlay(if self.overlay == o { Overlay::None } else { o });
    }
}

// ------------------------------------------------------------------ frame

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if let Some(f) = self.fatal.clone() {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(120.0);
                    ui.label(RichText::new("Thunder Share").size(28.0).family(semibold()));
                    ui.add_space(12.0);
                    ui.add(egui::Label::new(RichText::new(f).color(BAD)).selectable(true));
                });
            });
            return;
        }
        if !self.icon_sent {
            // Some backends (winit X11 under XWayland) drop the creation-time icon; set it again.
            ctx.send_viewport_cmd(egui::ViewportCommand::Icon(Some(std::sync::Arc::new(theme::app_icon(256)))));
            self.icon_sent = true;
        }
        let (focused, minimized) = ctx.input(|i| (i.viewport().focused.unwrap_or(true), i.viewport().minimized.unwrap_or(false)));
        self.focus_gained = focused && !self.focused;
        self.focused = focused;
        self.minimized = minimized;

        self.apply_theme(ctx);
        self.pump_events();
        self.refresh();
        self.poll_firewall();
        self.poll_free_space();
        self.handle_drops(ctx);
        let pal = Pal::of(ctx);

        egui::TopBottomPanel::top("top").frame(egui::Frame::new().fill(pal.bar).inner_margin(egui::Margin::symmetric(20, 12))).show(
            ctx,
            |ui| {
                self.top_bar(ui, &pal);
            },
        );

        egui::CentralPanel::default().frame(egui::Frame::new().fill(pal.bg).inner_margin(egui::Margin::symmetric(24, 18))).show(
            ctx,
            |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    theme::centered_column(ui, 760.0, |ui| match self.overlay {
                        Overlay::Activity => self.activity_page(ui, &pal),
                        Overlay::History => self.history_page(ui, &pal),
                        Overlay::Settings => self.settings_page(ui, &pal),
                        Overlay::Speed => self.speed_page(ui, &pal),
                        Overlay::None => match self.step {
                            Step::Connect => self.step_connect(ui, &pal),
                            Step::Select => self.step_select(ui, &pal),
                            Step::Review => self.step_review(ui, &pal),
                            Step::Transfer => self.step_transfer(ui, &pal),
                            Step::Done => self.step_done(ui, &pal),
                        },
                    });
                });
            },
        );

        self.modals(ctx, &pal);
        self.toasts_area(ctx, &pal);
        self.launch_picker(frame);
        #[cfg(feature = "screenshot")]
        self.screenshot_hook(ctx);
        #[cfg(not(feature = "screenshot"))]
        let _ = frame;

        let busy = self.transfers.iter().any(|t| matches!(t.state, TransferState::Active))
            || self.sending.is_some()
            || self.pair_pending.is_some()
            || self.fw.job.is_some()
            || self.speed.as_ref().is_some_and(|s| s.running());
        // Background results wake the UI themselves; this only keeps clocks, progress and
        // periodic checks moving. Minimised windows tick slowly.
        let next = if self.minimized {
            Duration::from_secs(2)
        } else if busy {
            Duration::from_millis(100)
        } else if self.step == Step::Connect && self.overlay == Overlay::None {
            Duration::from_millis(500)
        } else {
            Duration::from_secs(1)
        };
        ctx.request_repaint_after(next);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(n) = &self.node {
            n.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incoming_transfer_takes_over_only_an_idle_wizard() {
        assert!(wizard_idle(Step::Connect, Overlay::None, false, false, false));
        assert!(wizard_idle(Step::Select, Overlay::None, false, false, false));
        // Files chosen, an overlay open, a send starting or another page: announce only.
        assert!(!wizard_idle(Step::Select, Overlay::None, true, false, false));
        assert!(!wizard_idle(Step::Connect, Overlay::Settings, false, false, false));
        assert!(!wizard_idle(Step::Connect, Overlay::None, false, false, true));
        assert!(!wizard_idle(Step::Review, Overlay::None, false, false, false));
        assert!(!wizard_idle(Step::Transfer, Overlay::None, false, true, false));
    }
}
