//! Outgoing transfers: offer, accept handling, data-stream runs, completion.

use super::*;

impl Node {
    // -------------------------------------------------------------- outgoing

    /// Send files/folders to a paired peer. Returns the transfer ID immediately; progress
    /// is reported through snapshots and events.
    pub async fn send(&self, peer: DeviceId, paths: Vec<PathBuf>) -> Result<TransferId, NodeError> {
        if !self.is_trusted(&peer) && self.conn(&peer).is_none() && self.settings().auto_pair {
            // Connecting may auto-pair (Thunderbolt link, or any network if enabled).
            self.connect_peer(peer, None).await?;
        }
        if !self.is_trusted(&peer) {
            return err("this device is not paired yet — pair first");
        }
        if paths.is_empty() {
            return err("nothing to send");
        }
        let hidden = self.settings().include_hidden;
        let (sources, report) =
            tokio::task::spawn_blocking(move || scan_sources(&paths, hidden)).await.map_err(|e| NodeError::Msg(e.to_string()))??;
        if sources.is_empty() {
            return err("nothing to send (only symbolic links or special files were selected)");
        }
        // Connect before registering anything: a send that cannot reach the peer leaves
        // no transfer behind (it would otherwise be resumed later as a duplicate).
        if self.conn(&peer).is_none() {
            self.connect_peer(peer, None).await?;
        }
        let s = self.settings();
        let id = TransferId::random();
        let t = self.make_outgoing(id, peer, sources, s.block_size, s.streams, now_unix_ms());
        {
            let mut st = t.st.lock().unwrap();
            for p in report.skipped_symlinks {
                st.errors.push(format!("skipped symbolic link {}", p.display()));
            }
            for p in report.skipped_special {
                st.errors.push(format!("skipped special file {}", p.display()));
            }
            st.errors.extend(report.errors);
        }
        self.persist_outgoing(&t);
        self.inner.outgoing.lock().unwrap().insert(id, t.clone());
        self.offer(&t, false).await;
        Ok(id)
    }

    /// Send to an address (connects first). The peer must already be paired.
    pub async fn send_to_addr(&self, addr: SocketAddr, paths: Vec<PathBuf>) -> Result<TransferId, NodeError> {
        let existing =
            self.inner.conns.lock().unwrap().iter().find(|(_, c)| c.remote == unmap(addr) || c.dial == Some(unmap(addr))).map(|(k, _)| *k);
        let id = match existing {
            Some(id) => id,
            None => self.connect(addr).await?,
        };
        self.send(id, paths).await
    }

    pub(super) fn make_outgoing(
        &self,
        id: TransferId,
        peer: DeviceId,
        sources: Vec<SourceEntry>,
        block_size: u32,
        streams: u8,
        started: u64,
    ) -> Arc<OutTx> {
        let total_bytes = sources.iter().map(|s| s.entry.size()).sum();
        let name = self
            .conn(&peer)
            .map(|c| c.name)
            .or_else(|| self.inner.trust.lock().unwrap().get(&peer).map(|t| t.name.clone()))
            .unwrap_or_default();
        let (pause_tx, _) = watch::channel(false);
        Arc::new(OutTx {
            id,
            peer,
            peer_name: Mutex::new(name),
            sources: Arc::new(sources),
            block_size,
            streams,
            total_bytes,
            started_ms: started,
            pause_tx,
            last_addr: Mutex::new(self.best_addr(&peer)),
            st: Mutex::new(OutState {
                state: TransferState::Offered,
                done: HashSet::new(),
                failed: HashMap::new(),
                expected: HashSet::new(),
                skipped: HashSet::new(),
                base_bytes: 0,
                errors: vec![],
                run: None,
                paused_local: false,
                paused_remote: false,
                resend_rounds: 0,
                stream_restarts: 0,
                rate: RateMeter::new(),
                finished_ms: 0,
            }),
        })
    }

    pub(super) fn persist_outgoing(&self, t: &OutTx) {
        let st = OutgoingState {
            id: t.id,
            peer: t.peer,
            peer_name: t.peer_name.lock().unwrap().clone(),
            sources: t.sources.iter().map(|s| (s.entry.clone(), s.local.clone())).collect(),
            block_size: t.block_size,
            streams: t.streams,
            started_ms: t.started_ms,
            last_addr: *t.last_addr.lock().unwrap(),
        };
        let p = self.inner.paths.outgoing_dir().join(format!("{}.json", t.id.to_hex()));
        if let Err(e) = crate::util::atomic_write(&p, &serde_json::to_vec(&st).expect("ser"), false) {
            tracing::warn!("cannot persist outgoing transfer: {e}");
        }
    }

    pub(super) fn unpersist_outgoing(&self, id: &TransferId) {
        let _ = std::fs::remove_file(self.inner.paths.outgoing_dir().join(format!("{}.json", id.to_hex())));
    }

    pub(super) async fn offer(&self, t: &Arc<OutTx>, resume: bool) {
        let Some(c) = self.conn(&t.peer).filter(|_| self.is_trusted(&t.peer)) else {
            // Not connected, or the device was forgotten: wait (resumable) until it is back.
            let mut s = t.st.lock().unwrap();
            if !s.state.is_finished() {
                s.state = TransferState::Interrupted;
            }
            return;
        };
        *t.peer_name.lock().unwrap() = c.name.clone();
        if c.dial.is_some() {
            *t.last_addr.lock().unwrap() = c.dial;
        }
        {
            let mut s = t.st.lock().unwrap();
            if s.state.is_finished() {
                return;
            }
            if !resume || matches!(s.state, TransferState::Interrupted) {
                s.state = TransferState::Offered;
            }
        }
        let entries: Vec<Entry> = t.sources.iter().map(|s| s.entry.clone()).collect();
        let ok =
            c.tx.send(Msg::Offer {
                transfer: t.id,
                total_entries: entries.len() as u32,
                total_bytes: t.total_bytes,
                block_size: t.block_size,
                streams: t.streams,
                resume,
            })
            .await
            .is_ok();
        if !ok {
            return;
        }
        for (i, chunk) in entries.chunks(MAX_ENTRIES_PER_PAGE).enumerate() {
            let m = Msg::OfferEntries { transfer: t.id, first_index: (i * MAX_ENTRIES_PER_PAGE) as u32, entries: chunk.to_vec() };
            if c.tx.send(m).await.is_err() {
                return;
            }
        }
        self.emit(NodeEvent::TransferUpdated { transfer: t.id });
    }

    pub(super) async fn resume_interrupted_for(&self, peer: DeviceId) {
        let list: Vec<Arc<OutTx>> = self
            .inner
            .outgoing
            .lock()
            .unwrap()
            .values()
            .filter(|t| t.peer == peer && t.st.lock().unwrap().state == TransferState::Interrupted)
            .cloned()
            .collect();
        for t in list {
            tracing::info!("resuming transfer {:?} to {peer}", t.id);
            self.offer(&t, true).await;
        }
    }

    pub(super) async fn on_accept(&self, peer: DeviceId, id: TransferId, skip: Vec<u32>, partial: Vec<PartialFile>) {
        let Some(t) = self.inner.outgoing.lock().unwrap().get(&id).cloned() else { return };
        if t.peer != peer {
            return;
        }
        let n = t.sources.len() as u32;
        if skip.iter().any(|&i| i >= n) || partial.iter().any(|p| p.file >= n) {
            tracing::warn!("invalid Accept from {peer}");
            return;
        }
        let too_many_rounds = {
            let mut s = t.st.lock().unwrap();
            if s.state.is_finished() {
                return;
            }
            if matches!(s.state, TransferState::Active) && s.run.is_some() {
                // Receiver reports missing blocks after SenderDone: resend round.
                s.resend_rounds += 1;
                s.resend_rounds > MAX_RESEND_ROUNDS
            } else {
                false
            }
        };
        if too_many_rounds {
            let msg = format!("the receiver still reported missing blocks after {MAX_RESEND_ROUNDS} resend rounds");
            self.fail_outgoing(&t, &msg).await;
            return;
        }
        let shared;
        let token;
        {
            let mut s = t.st.lock().unwrap();
            if s.state.is_finished() {
                return;
            }
            if let Some((c, _)) = s.run.take() {
                c.cancel();
            }
            let skipset: HashSet<u32> = skip.iter().copied().collect();
            let files: Vec<u32> = (0..n).filter(|i| t.sources[*i as usize].entry.is_file()).collect();
            s.skipped = files.iter().copied().filter(|i| skipset.contains(i)).collect();
            s.expected = files.iter().copied().filter(|i| !skipset.contains(i)).collect();
            let expected = s.expected.clone();
            s.done.retain(|f| expected.contains(f));
            let mut base: u64 = files.iter().filter(|i| skipset.contains(i)).map(|i| t.sources[*i as usize].entry.size()).sum();
            for p in &partial {
                let size = t.sources[p.file as usize].entry.size();
                for &(a, b) in &p.done {
                    let b = b.min(block_count(size, t.block_size));
                    for k in a..b {
                        base += block_len(size, t.block_size, k) as u64;
                    }
                }
            }
            s.base_bytes = base;
            token = self.inner.cancel.child_token();
            let paused = s.paused_local || s.paused_remote;
            let _ = t.pause_tx.send_replace(paused);
            shared = Arc::new(SendShared {
                queue: WorkQueue::build(&t.sources, t.block_size, &skip, &partial),
                sources: t.sources.clone(),
                block_size: t.block_size,
                sent_bytes: AtomicU64::new(0),
                paused: t.pause_tx.subscribe(),
                cancel: token.clone(),
                read_errors: Mutex::new(vec![]),
                current: Mutex::new(String::new()),
            });
            s.rate.reset_baseline(base);
            s.run = Some((token.clone(), shared.clone()));
            s.state = if paused { TransferState::Paused { local: s.paused_local, remote: s.paused_remote } } else { TransferState::Active };
        }
        self.emit(NodeEvent::TransferUpdated { transfer: id });
        tokio::spawn(self.clone().run_outgoing(t, shared, token));
    }

    pub(super) async fn run_outgoing(self, t: Arc<OutTx>, shared: Arc<SendShared>, token: CancellationToken) {
        let Some(addr) = self.conn(&t.peer).and_then(|c| c.dial) else {
            self.fail_outgoing(&t, "the receiver does not accept incoming connections").await;
            return;
        };
        let streams = if shared.queue.is_empty() { 0 } else { t.streams.max(1) };
        let mut set = tokio::task::JoinSet::new();
        for k in 0..streams {
            let node = self.clone();
            let sh = shared.clone();
            let id = t.id;
            set.spawn(async move {
                let (mut tls, _, _) = node.open_tls(addr, Role::Data { transfer: id, stream: k }).await?;
                run_stream(sh, &mut tls).await.map_err(NodeError::Io)?;
                let _ = write_msg(&mut tls, &Msg::Bye).await;
                let _ = tls.shutdown().await;
                Ok::<(), NodeError>(())
            });
        }
        let mut failure: Option<String> = None;
        while let Some(r) = set.join_next().await {
            match r {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    failure.get_or_insert(e.to_string());
                    token.cancel();
                }
                Err(e) => {
                    failure.get_or_insert(e.to_string());
                    token.cancel();
                }
            }
        }
        // Report files we could not read.
        let read_errors = std::mem::take(&mut *shared.read_errors.lock().unwrap());
        for (f, e) in read_errors {
            {
                let mut s = t.st.lock().unwrap();
                s.failed.insert(f, e.clone());
                s.errors.push(format!("{}: {e}", t.sources[f as usize].entry.path));
            }
            self.send_to(&t.peer, Msg::FileFailed { transfer: t.id, file: f, error: e }).await;
        }
        let state = t.st.lock().unwrap().state.clone();
        if state.is_finished() {
            return;
        }
        match failure {
            None => {
                self.send_to(&t.peer, Msg::SenderDone { transfer: t.id }).await;
            }
            Some(e) => {
                let restart = {
                    // Ownership check and take under one lock: an `Accept` in between
                    // would otherwise install a new run that we then orphan.
                    let mut s = t.st.lock().unwrap();
                    let still_ours = s.run.as_ref().is_some_and(|r| Arc::ptr_eq(&r.1, &shared));
                    if !still_ours {
                        return;
                    }
                    tracing::warn!("data stream failure on {:?}: {e}", t.id);
                    s.stream_restarts += 1;
                    // Keep showing the progress reached so far until the next Accept recomputes it.
                    if let Some((_, sh)) = s.run.take() {
                        s.base_bytes += sh.sent_bytes.load(Ordering::Relaxed);
                    }
                    s.state = TransferState::Interrupted;
                    s.stream_restarts <= MAX_STREAM_RESTARTS
                };
                self.emit(NodeEvent::TransferUpdated { transfer: t.id });
                if restart && self.conn(&t.peer).is_some() {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    self.offer(&t, true).await;
                } else if !restart {
                    self.fail_outgoing(&t, &format!("data connection keeps failing: {e}")).await;
                }
            }
        }
    }

    pub(super) fn on_file_done(&self, id: &TransferId, peer: &DeviceId, file: u32, _err: Option<String>) {
        let Some(t) = self.inner.outgoing.lock().unwrap().get(id).cloned() else { return };
        if &t.peer != peer {
            return;
        }
        let mut s = t.st.lock().unwrap();
        if s.expected.contains(&file) {
            s.done.insert(file);
        }
    }

    pub(super) async fn on_file_failed(&self, id: &TransferId, peer: &DeviceId, file: u32, error: String) {
        let out = self.inner.outgoing.lock().unwrap().get(id).cloned();
        if let Some(t) = out {
            if &t.peer == peer && (file as usize) < t.sources.len() {
                let mut s = t.st.lock().unwrap();
                // Reported again on every resume; record it once.
                if !s.failed.contains_key(&file) {
                    s.errors.push(format!("{}: {}", t.sources[file as usize].entry.path, error));
                    s.failed.insert(file, error);
                }
            }
            return;
        }
        // Sender told us a file is unavailable.
        let t = self.inner.incoming.lock().unwrap().get(id).cloned();
        let Some(t) = t.filter(|t| &t.peer == peer) else { return };
        let Some(inc) = t.inc.get().cloned() else { return };
        let complete = {
            let mut g = inc.lock().unwrap();
            g.fail_file(file, &error);
            g.is_complete()
        };
        if complete && self.complete_incoming(&t) {
            self.send_to(&t.peer, Msg::TransferComplete { transfer: t.id }).await;
        }
    }

    pub(super) async fn fail_outgoing(&self, t: &Arc<OutTx>, msg: &str) {
        self.send_to(&t.peer, Msg::Cancel { transfer: t.id, reason: msg.to_string() }).await;
        self.finish_outgoing(&t.id, TransferState::Failed(msg.to_string()));
    }

    pub(super) fn finish_outgoing(&self, id: &TransferId, state: TransferState) {
        let Some(t) = self.inner.outgoing.lock().unwrap().get(id).cloned() else { return };
        let (done_files, rate) = {
            let mut s = t.st.lock().unwrap();
            if s.state.is_finished() {
                return;
            }
            if let Some((c, _)) = s.run.take() {
                c.cancel();
            }
            s.state = state.clone();
            s.finished_ms = now_unix_ms();
            (s.done_files(), s.rate.rate())
        };
        self.unpersist_outgoing(id);
        let peer_name = t.peer_name.lock().unwrap().clone();
        let elapsed = (now_unix_ms().saturating_sub(t.started_ms)) as f64 / 1000.0;
        self.record_history(HistoryEntry {
            transfer: id.to_hex(),
            direction: history::Direction::Outgoing,
            peer_name: peer_name.clone(),
            peer_id: t.peer.to_hex(),
            started_ms: t.started_ms,
            finished_ms: now_unix_ms(),
            files: done_files,
            bytes: t.total_bytes,
            outcome: outcome_of(&state),
            avg_rate: if elapsed > 0.0 && state == TransferState::Completed { t.total_bytes as f64 / elapsed } else { rate },
            location: t.sources.first().map(|s| s.local.display().to_string()).unwrap_or_default(),
            message: state.label(),
        });
        self.emit(NodeEvent::TransferFinished { transfer: *id, direction: Direction::Outgoing, state, peer_name });
    }

    pub(super) fn record_history(&self, e: HistoryEntry) {
        self.inner.history.lock().unwrap().push(e);
    }
}
