//! Connections: dialing and accepting, the TLS/Hello handshake, control-channel
//! reader/writer, link speed test, discovery sightings and housekeeping.

use super::*;

impl Node {
    // ------------------------------------------------------------ connections

    /// Connect (control channel) to a peer address. Returns the peer's device ID.
    pub async fn connect(&self, addr: SocketAddr) -> Result<DeviceId, NodeError> {
        self.connect_expected(addr, None).await
    }

    pub(super) async fn connect_expected(&self, addr: SocketAddr, expected: Option<DeviceId>) -> Result<DeviceId, NodeError> {
        let mode = self.settings().network_mode;
        if !addr_allowed(&addr, &self.interfaces(), mode) {
            return err(format!(
                "{addr} is not on a Thunderbolt/USB4 network interface (enable \"Allow Ethernet/other networks\" to use it)"
            ));
        }
        let (tls, peer, ack) = self.open_tls(addr, Role::Control).await?;
        if expected.is_some_and(|id| id != peer) {
            return err(format!("{addr} belongs to a different computer than the selected peer"));
        }
        let Msg::HelloAck { device_name, .. } = ack else { return err("unexpected handshake reply") };
        if let Ok(local) = tls.tcp().local_addr() {
            self.maybe_auto_pair(peer, &device_name, local, addr);
        }
        self.register_control(tls, peer, device_name, self.inner.ident.id, addr, Some(addr), None);
        Ok(peer)
    }

    pub(super) async fn open_tls(&self, addr: SocketAddr, role: Role) -> Result<(TlsStream, DeviceId, Msg), NodeError> {
        let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr))
            .await
            .map_err(|_| NodeError::Msg(format!("connection to {addr} timed out")))?
            .map_err(|e| NodeError::Msg(format!("connection to {addr} failed: {e}")))?;
        tune_socket(&tcp, matches!(role, Role::Data { .. } | Role::SpeedTest { .. }));
        let tls = tokio::time::timeout(HANDSHAKE_TIMEOUT, self.inner.tls.connector.connect(server_name(), tcp))
            .await
            .map_err(|_| NodeError::Msg("TLS handshake timed out".into()))?
            .map_err(|e| NodeError::Msg(format!("TLS handshake failed: {e}")))?;
        let mut tls = TlsStream::Client(Box::new(tls));
        if !tls.alpn_ok() {
            return err("peer does not speak tshare/1");
        }
        let peer = tls.peer_id().ok_or_else(|| NodeError::Msg("peer sent no certificate".into()))?;
        if peer == self.inner.ident.id {
            return err("refusing to connect to ourselves");
        }
        write_msg(
            &mut tls,
            &Msg::Hello {
                version: PROTOCOL_VERSION,
                min_version: MIN_PROTOCOL_VERSION,
                device_name: self.settings().device_name,
                os: os_name(),
                app_version: env!("CARGO_PKG_VERSION").into(),
                listen_port: self.listen_port(),
                role,
            },
        )
        .await?;
        let mut buf = Vec::new();
        let ack = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame_limited(&mut tls, &mut buf, false, MAX_CONTROL_FRAME_UNTRUSTED))
            .await
            .map_err(|_| NodeError::Msg("handshake reply timed out".into()))??;
        match ack {
            Frame::Control(m @ Msg::HelloAck { version, .. }) if version >= MIN_PROTOCOL_VERSION => Ok((tls, peer, m)),
            Frame::Control(Msg::Error { message }) => err(format!("peer refused: {message}")),
            _ => err("incompatible peer"),
        }
    }

    /// Trust `peer` without a code comparison if the auto-pair policy allows it for the
    /// link the connection uses. "Over Thunderbolt" means both ends of the TCP connection
    /// are on the same Thunderbolt/USB4 link ([`thunderbolt_link_of`]) and the remote
    /// address is not also on-link through another interface: our local address alone
    /// proves nothing, since a LAN host can reach it through Wi-Fi/Ethernet (weak host
    /// model). Devices the user forgot are never auto-paired.
    pub(super) fn maybe_auto_pair(&self, peer: DeviceId, name: &str, local: SocketAddr, remote: SocketAddr) -> bool {
        if self.is_trusted(&peer) {
            return true;
        }
        let s = self.settings();
        if !s.auto_pair {
            return false;
        }
        let ifaces = self.interfaces();
        let on_tb = thunderbolt_link_of(&local, &remote, &ifaces).is_some() && !reachable_off_thunderbolt(&remote, &ifaces);
        if !on_tb && !s.auto_pair_any_network {
            return false;
        }
        let name = crate::config::truncate_utf8(name, MAX_NAME_BYTES).to_string();
        if !self.inner.trust.lock().unwrap().add_auto(peer, &name) {
            tracing::info!("not auto-pairing {name} ({peer}): the device was forgotten; pair with a code");
            return false;
        }
        tracing::info!(
            "auto-paired with {name} ({peer}) via {}",
            if on_tb { "Thunderbolt link" } else { "network (auto_pair_any_network)" }
        );
        self.emit(NodeEvent::PairingResult { peer, name, ok: true, message: "paired automatically on connect".into() });
        self.emit(NodeEvent::PeersChanged);
        true
    }

    pub(super) fn is_trusted(&self, id: &DeviceId) -> bool {
        self.inner.trust.lock().unwrap().is_trusted(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn register_control(
        &self,
        tls: TlsStream,
        peer: DeviceId,
        name: String,
        initiator: DeviceId,
        remote: SocketAddr,
        dial: Option<SocketAddr>,
        untrusted_slot: Option<CountSlot>,
    ) {
        let name = crate::config::truncate_utf8(&name, MAX_NAME_BYTES).to_string();
        let sas = tls.pairing_code(self.inner.ident.id).unwrap_or_default();
        let (tx, rx) = mpsc::channel::<Msg>(1024);
        let cancel = self.inner.cancel.child_token();
        let conn_id = self.inner.next_conn_id.fetch_add(1, Ordering::Relaxed);
        let h = ConnHandle {
            conn_id,
            tx,
            remote: unmap(remote),
            dial: dial.map(unmap),
            initiator,
            cancel: cancel.clone(),
            name: name.clone(),
            sas,
        };
        {
            let mut conns = self.inner.conns.lock().unwrap();
            if let Some(old) = conns.get(&peer) {
                // Deterministic tie-break for simultaneous connects: keep the connection
                // initiated by the smaller device ID.
                let keep_old = old.initiator < h.initiator;
                if keep_old {
                    tracing::debug!("duplicate control connection to {peer}; keeping existing");
                    cancel.cancel();
                    return;
                }
                old.cancel.cancel();
            }
            conns.insert(peer, h.clone());
        }
        self.inner.trust.lock().unwrap().touch(&peer, &name);
        tracing::info!("control connection with {name} ({peer}) via {remote}");
        self.emit(NodeEvent::Connected { peer, name: name.clone() });
        self.emit(NodeEvent::PeersChanged);
        tokio::spawn(self.clone().run_control(tls, peer, h, rx, untrusted_slot));
        // Resume interrupted outgoing transfers to this peer.
        if self.settings().auto_resume {
            let node = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                node.resume_interrupted_for(peer).await;
            });
        }
    }

    /// Close the control connection to a peer (transfers become interrupted).
    pub fn disconnect(&self, peer: &DeviceId) {
        let c = self.inner.conns.lock().unwrap().get(peer).cloned();
        if let Some(c) = c {
            c.cancel.cancel();
        }
    }

    /// Whether a control connection to `peer` is up.
    pub fn is_connected(&self, peer: &DeviceId) -> bool {
        self.conn(peer).is_some()
    }

    pub(super) fn conn(&self, peer: &DeviceId) -> Option<ConnHandle> {
        self.inner.conns.lock().unwrap().get(peer).cloned()
    }

    pub(super) async fn send_to(&self, peer: &DeviceId, m: Msg) -> bool {
        match self.conn(peer) {
            Some(c) => c.tx.send(m).await.is_ok(),
            None => false,
        }
    }

    /// Queue a message that must not be lost (terminal or per-file outcome) from a
    /// blocking thread: waits for room instead of dropping it when the queue is full.
    pub(super) fn send_from_blocking(&self, peer: &DeviceId, m: Msg) {
        if let Some(c) = self.conn(peer) {
            let _ = c.tx.blocking_send(m);
        }
    }

    pub(super) async fn run_control(
        self,
        tls: TlsStream,
        peer: DeviceId,
        h: ConnHandle,
        mut rx: mpsc::Receiver<Msg>,
        untrusted_slot: Option<CountSlot>,
    ) {
        let (mut rd, mut wr) = tokio::io::split(tls);
        let cancel = h.cancel.clone();
        let writer = {
            let cancel = cancel.clone();
            tokio::spawn(async move {
                let mut ping = tokio::time::interval(PING_INTERVAL);
                let mut nonce = 0u64;
                loop {
                    let m = tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = ping.tick() => { nonce += 1; Msg::Ping { nonce } }
                        m = rx.recv() => match m { Some(m) => m, None => break },
                    };
                    let bye = m == Msg::Bye;
                    if write_msg(&mut wr, &m).await.is_err() {
                        break;
                    }
                    if bye {
                        break;
                    }
                }
                cancel.cancel();
                let _ = wr.shutdown().await;
            })
        };
        let mut buf = Vec::new();
        let mut pending: Option<PendingOffer> = None;
        // Unpaired connections get an absolute lifetime (not an idle timer that any
        // message could reset); a pairing prompt extends it once.
        let mut untrusted_deadline = Instant::now() + UNTRUSTED_LIFETIME;
        let mut extended = false;
        let mut untrusted_slot = untrusted_slot;
        let reason: String = loop {
            let limit = if self.is_trusted(&peer) { MAX_CONTROL_FRAME } else { MAX_CONTROL_FRAME_UNTRUSTED };
            let r = tokio::select! {
                _ = cancel.cancelled() => break "closed".into(),
                r = tokio::time::timeout(PEER_TIMEOUT, read_frame_limited(&mut rd, &mut buf, false, limit)) => r,
            };
            let msg = match r {
                Err(_) => break "peer stopped responding".into(),
                Ok(Err(ProtoError::Closed)) => break "peer closed the connection".into(),
                Ok(Err(e)) => break format!("{e}"),
                Ok(Ok(Frame::Control(m))) => m,
                Ok(Ok(Frame::Data(_))) => break "unexpected data".into(),
            };
            let trusted = self.is_trusted(&peer);
            if trusted {
                // Paired now: no longer counts against the unpaired-connection cap.
                untrusted_slot = None;
            } else {
                if !extended && self.inner.pairing.lock().unwrap().contains_key(&peer) {
                    untrusted_deadline = untrusted_deadline.max(Instant::now() + PAIRING_TIMEOUT);
                    extended = true;
                }
                if Instant::now() > untrusted_deadline {
                    break "unpaired connection timed out".into();
                }
            }
            match msg {
                Msg::Ping { nonce } => {
                    // Droppable: a missing Pong only matters if everything else stops too.
                    let _ = h.tx.try_send(Msg::Pong { nonce });
                }
                Msg::Pong { .. } => {}
                Msg::Bye => break "peer said goodbye".into(),
                Msg::PairRequest => self.on_pair_request(peer, &h),
                Msg::PairConfirm { accept } => self.on_pair_confirm(peer, &h, accept, true),
                Msg::Error { message } => tracing::warn!("peer {peer} reported: {message}"),
                other if !trusted => {
                    if let Some(t) = offer_transfer_id(&other) {
                        let _ = h.tx.send(Msg::Reject { transfer: t, reason: RejectReason::NotPaired }).await;
                    }
                }
                Msg::Offer { transfer, total_entries, total_bytes, block_size, streams, resume } => {
                    // A new offer replaces (and releases) one still being assembled.
                    pending = None;
                    if let Err(e) = validate_offer_params(total_entries, block_size, streams) {
                        tracing::warn!("bad offer from {peer}: {e}");
                        let _ = h.tx.send(Msg::Reject { transfer, reason: RejectReason::InvalidManifest }).await;
                        continue;
                    }
                    let charge = ManifestCharge::new(&self.inner.manifest_bytes);
                    pending = Some(PendingOffer { transfer, total_entries, total_bytes, block_size, resume, entries: Vec::new(), charge });
                }
                Msg::OfferEntries { transfer, first_index, entries } => {
                    let Some(p) = pending.as_mut().filter(|p| p.transfer == transfer) else { continue };
                    if first_index as usize != p.entries.len()
                        || entries.len() > MAX_ENTRIES_PER_PAGE
                        || p.entries.len() + entries.len() > p.total_entries as usize
                    {
                        pending = None;
                        let _ = h.tx.send(Msg::Reject { transfer, reason: RejectReason::InvalidManifest }).await;
                        continue;
                    }
                    if !p.charge.grow(entries.iter().map(entry_cost).sum()) {
                        pending = None;
                        tracing::warn!("offer from {peer} refused: too much manifest data pending");
                        let _ = h.tx.send(Msg::Reject { transfer, reason: RejectReason::Busy }).await;
                        continue;
                    }
                    p.entries.extend(entries);
                    if p.entries.len() == p.total_entries as usize {
                        let p = pending.take().unwrap();
                        self.on_offer_complete(peer, &h, p).await;
                    }
                }
                Msg::Accept { transfer, skip_files, partial } => self.on_accept(peer, transfer, skip_files, partial).await,
                Msg::Reject { transfer, reason } => {
                    let ok = self.inner.outgoing.lock().unwrap().get(&transfer).is_some_and(|t| t.peer == peer);
                    if ok {
                        self.finish_outgoing(&transfer, TransferState::Rejected(reason.to_string()));
                    }
                }
                Msg::Pause { transfer } => self.set_remote_pause(&transfer, &peer, true),
                Msg::Resume { transfer } => self.set_remote_pause(&transfer, &peer, false),
                Msg::Cancel { transfer, reason } => self.on_remote_cancel(&transfer, &peer, &reason),
                Msg::FileDone { transfer, file } => self.on_file_done(&transfer, &peer, file, None),
                Msg::FileFailed { transfer, file, error } => self.on_file_failed(&transfer, &peer, file, error).await,
                Msg::SenderDone { transfer } => {
                    // Draining can take a while on slow disks; keep reading control messages.
                    tokio::spawn(self.clone().on_sender_done(transfer, peer));
                }
                Msg::TransferComplete { transfer } => {
                    let ok = self.inner.outgoing.lock().unwrap().get(&transfer).is_some_and(|t| t.peer == peer);
                    if ok {
                        self.finish_outgoing(&transfer, TransferState::Completed);
                    }
                }
                Msg::Hello { .. } | Msg::HelloAck { .. } => break "unexpected handshake message".into(),
            }
        };
        cancel.cancel();
        drop(untrusted_slot);
        let _ = writer.await;
        let removed = {
            let mut conns = self.inner.conns.lock().unwrap();
            if conns.get(&peer).is_some_and(|c| c.conn_id == h.conn_id) {
                conns.remove(&peer);
                true
            } else {
                false
            }
        };
        if removed {
            tracing::info!("disconnected from {} ({peer}): {reason}", h.name);
            self.peer_gone(&peer, &h.name, true);
        }
    }

    /// Everything that follows losing the control connection to `peer` (already removed
    /// from `conns`): pairing aborted, transfers interrupted, events. With
    /// `keep_approvals`, offers awaiting the user's decision survive for
    /// [`APPROVAL_GRACE`] so a quick reconnect finds them.
    pub(super) fn peer_gone(&self, peer: &DeviceId, name: &str, keep_approvals: bool) {
        self.inner.pairing.lock().unwrap().remove(peer);
        self.interrupt_peer(peer, keep_approvals);
        self.emit(NodeEvent::Disconnected { peer: *peer, name: name.to_string() });
        self.emit(NodeEvent::PeersChanged);
    }

    pub(super) async fn accept_loop(self, l: TcpListener) {
        loop {
            let (s, remote) = tokio::select! {
                _ = self.inner.cancel.cancelled() => return,
                r = l.accept() => match r {
                    Ok(v) => v,
                    Err(e) => { tracing::warn!("accept: {e}"); tokio::time::sleep(Duration::from_millis(100)).await; continue; }
                },
            };
            let Ok(permit) = self.inner.handshakes.clone().try_acquire_owned() else {
                tracing::warn!("too many pending handshakes; dropping {remote}");
                continue;
            };
            let node = self.clone();
            tokio::spawn(async move {
                if let Err(e) = node.handle_inbound(s, remote, permit).await {
                    tracing::debug!("inbound {remote}: {e}");
                }
            });
        }
    }

    /// Handshake an inbound connection, then serve its role. `permit` (one of
    /// [`MAX_PENDING_HANDSHAKES`]) is released as soon as the handshake is done, so
    /// long-running data or speed-test sessions never block new connections.
    pub(super) async fn handle_inbound(&self, s: TcpStream, remote: SocketAddr, permit: OwnedSemaphorePermit) -> Result<(), NodeError> {
        let local = s.local_addr()?;
        let mode = self.settings().network_mode;
        if mode == NetworkMode::ThunderboltOnly && thunderbolt_link_of(&local, &remote, &self.interfaces()).is_none() {
            return err(format!("connection from {remote} to {local} is not on a Thunderbolt link; refused"));
        }
        let tls = tokio::time::timeout(HANDSHAKE_TIMEOUT, self.inner.tls.acceptor.accept(s))
            .await
            .map_err(|_| NodeError::Msg("TLS handshake timeout".into()))?
            .map_err(|e| NodeError::Msg(format!("TLS: {e}")))?;
        let mut tls = TlsStream::Server(Box::new(tls));
        if !tls.alpn_ok() {
            return err("bad ALPN");
        }
        let peer = tls.peer_id().ok_or_else(|| NodeError::Msg("no client certificate".into()))?;
        let mut buf = Vec::new();
        let hello = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame_limited(&mut tls, &mut buf, false, MAX_CONTROL_FRAME_UNTRUSTED))
            .await
            .map_err(|_| NodeError::Msg("hello timeout".into()))??;
        let Frame::Control(Msg::Hello { version, min_version, device_name, role, listen_port, .. }) = hello else {
            return err("expected Hello");
        };
        if version < MIN_PROTOCOL_VERSION || min_version > PROTOCOL_VERSION {
            let _ = write_msg(&mut tls, &Msg::Error { message: format!("unsupported protocol version {version}") }).await;
            return err("version mismatch");
        }
        if role == Role::Control {
            self.maybe_auto_pair(peer, &device_name, local, remote);
        }
        let trusted = self.is_trusted(&peer);
        let ack = Msg::HelloAck {
            version: PROTOCOL_VERSION,
            device_name: self.settings().device_name,
            os: os_name(),
            app_version: env!("CARGO_PKG_VERSION").into(),
            trusted,
            listen_port: self.listen_port(),
        };
        match role {
            Role::Control => {
                let slot = if trusted {
                    None
                } else {
                    let Some(slot) = CountSlot::try_new(&self.inner.untrusted_controls, MAX_UNTRUSTED_CONTROLS) else {
                        let _ = write_msg(&mut tls, &Msg::Error { message: "too many unpaired connections".into() }).await;
                        return err("too many unpaired control connections");
                    };
                    Some(slot)
                };
                write_msg(&mut tls, &ack).await?;
                drop(permit);
                tune_socket(tls.tcp(), false);
                let dial = listen_port.filter(|p| *p != 0).map(|p| SocketAddr::new(remote.ip(), p));
                self.register_control(tls, peer, device_name, peer, remote, dial, slot);
                Ok(())
            }
            Role::SpeedTest { download, duration_ms, .. } => {
                if !trusted {
                    let _ = write_msg(&mut tls, &Msg::Error { message: "pair before running a speed test".into() }).await;
                    return err("speed test from unpaired device");
                }
                let Ok(_permit) = self.inner.speedtests.clone().try_acquire_owned() else {
                    let _ = write_msg(&mut tls, &Msg::Error { message: "busy".into() }).await;
                    return err("too many speed test streams");
                };
                write_msg(&mut tls, &ack).await?;
                drop(permit);
                tune_socket(tls.tcp(), true);
                let n = crate::speedtest::serve(tls, download, duration_ms).await?;
                tracing::debug!("speed test stream with {peer}: {} bytes ({})", n, if download { "sent" } else { "received" });
                Ok(())
            }
            Role::Data { transfer, stream } => {
                let t = self.inner.incoming.lock().unwrap().get(&transfer).cloned();
                let Some(t) = t.filter(|t| t.peer == peer && trusted) else {
                    let _ = write_msg(&mut tls, &Msg::Error { message: "unknown transfer".into() }).await;
                    return err("data connection for unknown transfer");
                };
                let Some(inc) = t.inc.get().cloned() else { return err("transfer not accepted") };
                let Some(slot) = StreamSlot::try_new(&t) else {
                    let _ = write_msg(&mut tls, &Msg::Error { message: "too many data streams".into() }).await;
                    return err("too many data streams for one transfer");
                };
                let cancel = t.streams_cancel.lock().unwrap().clone();
                write_msg(&mut tls, &ack).await?;
                drop(permit);
                tune_socket(tls.tcp(), true);
                tracing::debug!("data stream {stream} for {transfer:?} from {peer}");
                self.run_data_receiver(tls, t, inc, cancel).await;
                drop(slot);
                Ok(())
            }
        }
    }

    // --------------------------------------------------------------- speed test

    /// Measure memory-to-memory throughput to a paired peer: latency, then upload, then
    /// download, each for `seconds` (1–30) over `streams` parallel TLS connections.
    /// Progress is reported through [`NodeEvent::SpeedTest`].
    pub async fn speed_test(&self, peer: DeviceId, seconds: u32, streams: u8) -> Result<crate::speedtest::SpeedTestResult, NodeError> {
        use crate::speedtest::SpeedPhase;
        if !self.is_trusted(&peer) {
            return err("pair with this computer before testing the link");
        }
        if self.inner.speedtest_running.swap(true, Ordering::SeqCst) {
            return err("a speed test is already running");
        }
        struct Reset<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _reset = Reset(&self.inner.speedtest_running);
        let r = self.speed_test_inner(peer, seconds.clamp(1, 30), streams.clamp(1, MAX_STREAMS)).await;
        match &r {
            Ok(res) => {
                self.emit(NodeEvent::SpeedTest { peer, phase: SpeedPhase::Done, bps: res.upload_bps.max(res.download_bps), progress: 1.0 })
            }
            Err(_) => self.emit(NodeEvent::SpeedTest { peer, phase: SpeedPhase::Failed, bps: 0.0, progress: 0.0 }),
        }
        r
    }

    pub(super) async fn speed_test_inner(
        &self,
        peer: DeviceId,
        seconds: u32,
        streams: u8,
    ) -> Result<crate::speedtest::SpeedTestResult, NodeError> {
        use crate::speedtest::{self as st, SpeedPhase};
        if self.conn(&peer).is_none() {
            self.connect_peer(peer, None).await?;
        }
        let addr = self.best_addr(&peer).ok_or_else(|| NodeError::Msg("peer address unknown".into()))?;
        let dur_ms = seconds * 1000;
        let mut result = st::SpeedTestResult { streams, seconds: seconds as f64, ..Default::default() };

        // Latency + upload.
        self.emit(NodeEvent::SpeedTest { peer, phase: SpeedPhase::Latency, bps: 0.0, progress: 0.0 });
        let mut conns = Vec::new();
        for k in 0..streams {
            let (tls, _, _) = self.open_tls(addr, Role::SpeedTest { download: false, duration_ms: dur_ms, stream: k }).await?;
            conns.push(tls);
        }
        result.latency_ms = st::latency(&mut conns[0], 5).await?;
        let sent = Arc::new(AtomicU64::new(0));
        let start = Instant::now();
        let end = start + Duration::from_millis(dur_ms as u64);
        let mut set = tokio::task::JoinSet::new();
        for tls in conns {
            set.spawn(st::upload(tls, end, sent.clone()));
        }
        let reporter = self.spawn_speed_reporter(peer, SpeedPhase::Upload, sent.clone(), start, dur_ms);
        let mut received = 0u64;
        while let Some(r) = set.join_next().await {
            received += r.map_err(|e| NodeError::Msg(e.to_string()))??;
        }
        reporter.abort();
        result.upload_bps = received as f64 / start.elapsed().as_secs_f64();

        // Download.
        let got = Arc::new(AtomicU64::new(0));
        let mut set = tokio::task::JoinSet::new();
        let start = Instant::now();
        for k in 0..streams {
            let node = self.clone();
            let got = got.clone();
            set.spawn(async move {
                let (tls, _, _) = node.open_tls(addr, Role::SpeedTest { download: true, duration_ms: dur_ms, stream: k }).await?;
                st::download(tls, got, Duration::from_millis(dur_ms as u64) + Duration::from_secs(15)).await.map_err(NodeError::from)
            });
        }
        let reporter = self.spawn_speed_reporter(peer, SpeedPhase::Download, got.clone(), start, dur_ms);
        let mut total = 0u64;
        while let Some(r) = set.join_next().await {
            total += r.map_err(|e| NodeError::Msg(e.to_string()))??;
        }
        reporter.abort();
        result.download_bps = total as f64 / start.elapsed().as_secs_f64();
        Ok(result)
    }

    pub(super) fn spawn_speed_reporter(
        &self,
        peer: DeviceId,
        phase: crate::speedtest::SpeedPhase,
        counter: Arc<AtomicU64>,
        start: Instant,
        dur_ms: u32,
    ) -> tokio::task::JoinHandle<()> {
        let node = self.clone();
        tokio::spawn(async move {
            let mut meter = RateMeter::new();
            let mut tick = tokio::time::interval(Duration::from_millis(250));
            loop {
                tick.tick().await;
                let bps = meter.update(counter.load(Ordering::Relaxed));
                let progress = (start.elapsed().as_secs_f32() * 1000.0 / dur_ms as f32).min(1.0);
                node.emit(NodeEvent::SpeedTest { peer, phase, bps, progress });
            }
        })
    }

    // --------------------------------------------------------------- discovery

    pub(super) async fn sighting_loop(self, mut rx: mpsc::Receiver<crate::discovery::Sighting>) {
        while let Some(s) = rx.recv().await {
            let changed = {
                let mut m = self.inner.sightings.lock().unwrap();
                let e = m.entry(s.device_id).or_insert_with(|| Sighting { name: s.name.clone(), addrs: vec![], seen: Instant::now() });
                let new = e.addrs.is_empty() || e.name != s.name || !e.addrs.iter().any(|a| a.0 == s.addr);
                e.name = s.name.clone();
                e.seen = Instant::now();
                if !e.addrs.iter().any(|a| a.0 == s.addr) {
                    e.addrs.push((s.addr, s.thunderbolt, s.iface_index));
                    // Prefer Thunderbolt, then IPv6 link-local.
                    e.addrs.sort_by_key(|a| (!a.1, !a.0.is_ipv6()));
                    e.addrs.truncate(8);
                }
                new
            };
            if changed {
                self.emit(NodeEvent::PeersChanged);
            }
        }
    }

    pub(super) fn best_addr(&self, peer: &DeviceId) -> Option<SocketAddr> {
        if let Some(d) = self.conn(peer).and_then(|c| c.dial) {
            return Some(d);
        }
        let m = self.inner.sightings.lock().unwrap();
        m.get(peer).and_then(|s| s.addrs.first().map(|a| a.0))
    }

    /// Try every discovered route, retaining IPv6 preference without making it a single point of failure.
    pub(super) async fn connect_peer(&self, peer: DeviceId, fallback: Option<SocketAddr>) -> Result<(), NodeError> {
        if self.conn(&peer).is_some() {
            return Ok(());
        }
        let mut addrs: Vec<SocketAddr> =
            self.inner.sightings.lock().unwrap().get(&peer).map(|s| s.addrs.iter().map(|a| a.0).collect()).unwrap_or_default();
        if let Some(a) = fallback {
            if !addrs.contains(&a) {
                addrs.push(a);
            }
        }
        if addrs.is_empty() {
            return err("peer address unknown; wait for discovery or reconnect the cable");
        }
        let mut errors = Vec::new();
        for addr in addrs {
            if self.conn(&peer).is_some() {
                return Ok(());
            }
            match self.connect_expected(addr, Some(peer)).await {
                Ok(_) => return Ok(()),
                Err(e) => errors.push(e.to_string()),
            }
        }
        if self.conn(&peer).is_some() {
            return Ok(());
        }
        err(format!("Could not connect to the selected computer. Check the cable and firewall on both computers. {}", errors.join("; ")))
    }

    pub(super) async fn housekeeping_loop(self) {
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        let mut n: u64 = 0;
        loop {
            tokio::select! {
                _ = self.inner.cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            n += 1;
            self.update_rates();
            if n % 8 == 0 {
                // Interfaces (every 2 s).
                let list = tokio::task::spawn_blocking(crate::netif::list_interfaces).await.unwrap_or_default();
                let changed = *self.inner.ifaces.read().unwrap() != list;
                if changed {
                    *self.inner.ifaces.write().unwrap() = list;
                    self.emit(NodeEvent::InterfacesChanged);
                }
                // Persist receiver state: snapshot under the lock, sync + write off it.
                let incs: Vec<Arc<Mutex<Incoming>>> =
                    self.inner.incoming.lock().unwrap().values().filter_map(|t| t.inc.get().cloned()).collect();
                for i in incs {
                    // Each save first syncs the received data to disk (so state.json never
                    // claims blocks that are not durable). On slow disks (QLC SSDs, USB drives)
                    // frequent syncs stall the transfer, so checkpoint every 15 s; at most that
                    // much progress is redone after a crash. Pause, interruption and shutdown
                    // still save immediately.
                    let snap = i.lock().unwrap().snapshot_if_due(STATE_CHECKPOINT_SECS);
                    if let Some(snap) = snap {
                        tokio::task::spawn_blocking(move || {
                            if let Err(e) = snap.write() {
                                tracing::warn!("cannot save transfer state: {e}");
                            }
                        });
                    }
                }
            }
            if n % 4 == 0 {
                self.expire_orphaned_approvals();
            }
            if n % 4 == 0 {
                let expired = {
                    let mut m = self.inner.sightings.lock().unwrap();
                    let before = m.len();
                    m.retain(|_, s| s.seen.elapsed() < SIGHTING_TTL);
                    before != m.len()
                };
                if expired {
                    self.emit(NodeEvent::PeersChanged);
                }
            }
            if n % 12 == 0 && self.settings().auto_resume {
                self.reconnect_for_interrupted().await;
            }
        }
    }

    pub(super) fn update_rates(&self) {
        let outs: Vec<Arc<OutTx>> = self.inner.outgoing.lock().unwrap().values().cloned().collect();
        for t in outs {
            let mut s = t.st.lock().unwrap();
            if s.state == TransferState::Active {
                let sent = s.run.as_ref().map(|r| r.1.sent_bytes.load(Ordering::Relaxed)).unwrap_or(0);
                let total = s.base_bytes + sent;
                s.rate.update(total);
                drop(s);
                self.emit(NodeEvent::TransferUpdated { transfer: t.id });
            }
        }
        let ins: Vec<Arc<InTx>> = self.inner.incoming.lock().unwrap().values().cloned().collect();
        for t in ins {
            let bytes = t.inc.get().map(|i| i.lock().unwrap().bytes_done);
            let mut s = t.st.lock().unwrap();
            if s.state == TransferState::Active {
                if let Some(b) = bytes {
                    s.rate.update(b);
                }
                drop(s);
                self.emit(NodeEvent::TransferUpdated { transfer: t.id });
            }
        }
    }

    /// Cancel offers that lost their sender's control connection more than
    /// [`APPROVAL_GRACE`] ago and were not re-offered since (a re-offer clears the mark).
    pub(super) fn expire_orphaned_approvals(&self) {
        let ins: Vec<Arc<InTx>> = self.inner.incoming.lock().unwrap().values().cloned().collect();
        for t in ins {
            let expired = t.st.lock().unwrap().orphaned.is_some_and(|at| at.elapsed() > APPROVAL_GRACE);
            if expired {
                self.finish_incoming(&t, TransferState::Cancelled);
            }
        }
    }

    pub(super) async fn reconnect_for_interrupted(&self) {
        let peers: HashSet<DeviceId> = self
            .inner
            .outgoing
            .lock()
            .unwrap()
            .values()
            .filter(|t| t.st.lock().unwrap().state == TransferState::Interrupted)
            .map(|t| t.peer)
            .collect();
        // A forgotten device gets nothing until it is paired again.
        let peers: Vec<DeviceId> = peers.into_iter().filter(|p| self.is_trusted(p)).collect();
        for p in peers {
            if self.conn(&p).is_some() {
                self.resume_interrupted_for(p).await;
                continue;
            }
            {
                let mut lr = self.inner.last_reconnect.lock().unwrap();
                if lr.get(&p).is_some_and(|t| t.elapsed() < Duration::from_secs(3)) {
                    continue;
                }
                lr.insert(p, Instant::now());
            }
            let addr = self
                .best_addr(&p)
                .or_else(|| self.inner.outgoing.lock().unwrap().values().find(|t| t.peer == p).and_then(|t| *t.last_addr.lock().unwrap()));
            if let Some(a) = addr {
                let node = self.clone();
                tokio::spawn(async move {
                    if let Err(e) = node.connect_peer(p, Some(a)).await {
                        tracing::debug!("reconnect to {p} at {a}: {e}");
                    }
                });
            }
        }
    }
}

/// Seconds between durable receiver checkpoints (data sync + `state.json`) during a transfer.
const STATE_CHECKPOINT_SECS: f64 = 15.0;
