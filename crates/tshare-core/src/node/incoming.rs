//! Incoming transfers: offers and approval, data-stream receiving, block storage and
//! finalisation, drain after `SenderDone`, completion.

use super::*;

impl Node {
    // -------------------------------------------------------------- incoming

    pub(super) async fn on_offer_complete(&self, peer: DeviceId, h: &ConnHandle, p: PendingOffer) {
        let existing = self.inner.incoming.lock().unwrap().get(&p.transfer).cloned();
        if let Some(t) = existing {
            if t.peer != peer {
                let _ = h.tx.send(Msg::Reject { transfer: p.transfer, reason: RejectReason::InvalidManifest }).await;
                return;
            }
            let state = t.st.lock().unwrap().state.clone();
            if state.is_finished() {
                if state == TransferState::Completed {
                    let _ = h.tx.send(Msg::TransferComplete { transfer: p.transfer }).await;
                } else {
                    let _ = h.tx.send(Msg::Reject { transfer: p.transfer, reason: RejectReason::Declined }).await;
                }
                return;
            }
            let hash = crate::transfer::manifest_hash(&p.entries, p.block_size);
            match t.inc.get().cloned() {
                Some(inc) => {
                    let hash_ok = hash == inc.lock().unwrap().manifest_hash;
                    if !hash_ok {
                        let _ = h.tx.send(Msg::Reject { transfer: p.transfer, reason: RejectReason::InvalidManifest }).await;
                        return;
                    }
                    self.reaccept(&t, &inc).await;
                }
                None => {
                    // Still awaiting the user's decision: the re-offer (after a reconnect)
                    // reattaches to the same prompt if it is the same manifest.
                    let same = {
                        let mut s = t.st.lock().unwrap();
                        let same = s.pending.as_ref().is_none_or(|a| crate::transfer::manifest_hash(&a.entries, a.block_size) == hash);
                        if same {
                            s.orphaned = None;
                        }
                        same
                    };
                    if !same {
                        let _ = h.tx.send(Msg::Reject { transfer: p.transfer, reason: RejectReason::InvalidManifest }).await;
                    }
                }
            }
            return;
        }
        let comps = match validate_manifest(&p.entries, p.total_bytes) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("rejecting offer from {peer}: {e}");
                let _ = h.tx.send(Msg::Reject { transfer: p.transfer, reason: RejectReason::InvalidManifest }).await;
                return;
            }
        };
        let s = self.settings();
        // Only an offer that will be auto-accepted into the download folder is checked here.
        // Otherwise the user may still choose another folder (or drive), and
        // `accept_incoming` checks the folder actually chosen.
        if s.auto_accept_trusted {
            if let Err(e) = check_free_space(&s.download_dir, p.total_bytes) {
                let _ = h.tx.send(Msg::Reject { transfer: p.transfer, reason: RejectReason::InsufficientSpace }).await;
                self.emit(NodeEvent::Notice(format!("Rejected {} from {}: {e}", crate::util::fmt_bytes(p.total_bytes), h.name)));
                return;
            }
        }
        let files = p.entries.iter().filter(|e| e.is_file()).count() as u32;
        let preview = p.entries.iter().filter(|e| !e.path.contains('/')).take(20).map(|e| e.path.clone()).collect();
        let _ = p.resume;
        let pending = PendingApproval { entries: p.entries, comps, block_size: p.block_size, _charge: p.charge };
        let t = Arc::new(InTx::new(
            p.transfer,
            peer,
            h.name.clone(),
            p.total_bytes,
            files,
            preview,
            InState::new(TransferState::AwaitingApproval, Some(pending)),
        ));
        self.inner.incoming.lock().unwrap().insert(p.transfer, t.clone());
        if s.auto_accept_trusted {
            if let Err(e) = self.accept_incoming(p.transfer, None).await {
                tracing::warn!("auto-accept failed: {e}");
            }
        } else {
            self.emit(NodeEvent::IncomingOffer { transfer: p.transfer, peer_name: h.name.clone(), files, bytes: p.total_bytes });
        }
    }

    /// (Re)send `Accept` with what is still missing. Files that failed here are reported
    /// with `FileFailed` first, so a sender that restarted counts them as failed.
    pub(super) async fn reaccept(&self, t: &Arc<InTx>, inc: &Arc<Mutex<Incoming>>) {
        let (skip, partial, failed, bytes) = {
            let mut g = inc.lock().unwrap();
            g.close_handles();
            let (skip, partial) = g.resume_info();
            (skip, partial, g.failed_list(), g.bytes_done)
        };
        let paused = {
            let mut s = t.st.lock().unwrap();
            if s.state.is_finished() {
                return;
            }
            let paused = s.paused_local;
            s.state = if paused { TransferState::Paused { local: true, remote: false } } else { TransferState::Active };
            s.rate.reset_baseline(bytes);
            paused
        };
        let mut ok = true;
        for (file, error) in failed {
            ok &= self.send_to(&t.peer, Msg::FileFailed { transfer: t.id, file, error }).await;
        }
        ok &= self.send_to(&t.peer, Msg::Accept { transfer: t.id, skip_files: skip, partial }).await;
        if ok && paused {
            self.send_to(&t.peer, Msg::Pause { transfer: t.id }).await;
        }
        if !ok {
            // Not connected (for example accepted during a reconnect): resume on re-offer.
            let mut s = t.st.lock().unwrap();
            if !s.state.is_finished() {
                s.state = TransferState::Interrupted;
            }
        }
        self.emit(NodeEvent::TransferUpdated { transfer: t.id });
    }

    /// Accept an incoming offer, optionally into a specific folder.
    pub async fn accept_incoming(&self, id: TransferId, dest: Option<PathBuf>) -> Result<(), NodeError> {
        let t = self.inner.incoming.lock().unwrap().get(&id).cloned().ok_or_else(|| NodeError::Msg("unknown transfer".into()))?;
        let pending = t.st.lock().unwrap().pending.take();
        let Some(pending) = pending else { return err("transfer is not awaiting approval") };
        let s = self.settings();
        let dest = dest.unwrap_or(s.download_dir.clone());
        if let Err(e) = check_free_space(&dest, t.total_bytes) {
            // Keep the offer waiting so the user can pick a folder on another drive.
            t.st.lock().unwrap().pending = Some(pending);
            return Err(NodeError::InsufficientSpace(e));
        }
        let (peer, name, idx) = (t.peer, t.peer_name.clone(), self.inner.paths.incoming_dir());
        let inc = tokio::task::spawn_blocking(move || -> std::io::Result<Incoming> {
            let PendingApproval { entries, comps, block_size, _charge } = pending;
            let mut inc = Incoming::new(
                id,
                peer,
                name,
                entries,
                comps,
                block_size,
                dest,
                s.conflict_policy,
                s.verify_after_write,
                s.fsync_files,
                &idx,
            )?;
            inc.prepare();
            inc.save_state()?;
            Ok(inc)
        })
        .await
        .map_err(|e| NodeError::Msg(e.to_string()))?;
        let inc = match inc {
            Ok(i) => Arc::new(Mutex::new(i)),
            Err(e) => {
                self.send_to(&t.peer, Msg::Reject { transfer: id, reason: RejectReason::Declined }).await;
                self.finish_incoming(&t, TransferState::Failed(format!("cannot create destination: {e}")));
                return Err(e.into());
            }
        };
        if t.inc.set(inc.clone()).is_err() {
            return err("transfer was already accepted");
        }
        self.reaccept(&t, &inc).await;
        let complete = inc.lock().unwrap().is_complete();
        if complete && self.complete_incoming(&t) {
            self.send_to(&t.peer, Msg::TransferComplete { transfer: t.id }).await;
        }
        Ok(())
    }

    pub async fn reject_incoming(&self, id: TransferId) {
        self.reject_incoming_because(id, RejectReason::Declined).await
    }

    /// Reject an incoming offer, telling the sender why.
    pub async fn reject_incoming_because(&self, id: TransferId, reason: RejectReason) {
        let t = self.inner.incoming.lock().unwrap().get(&id).cloned();
        if let Some(t) = t {
            self.send_to(&t.peer, Msg::Reject { transfer: id, reason }).await;
            let why = if reason == RejectReason::Declined { "declined".to_string() } else { reason.to_string() };
            self.finish_incoming(&t, TransferState::Rejected(why));
        }
    }

    /// Read blocks from one data stream and hand them to a long-lived blocking writer
    /// through a bounded channel (backpressure reaches the socket). Ends on `Bye`, error,
    /// or when `cancel` fires (connection lost, transfer finished, device forgotten).
    pub(super) async fn run_data_receiver(&self, tls: TlsStream, t: Arc<InTx>, inc: Arc<Mutex<Incoming>>, cancel: CancellationToken) {
        let (mut rd, _wr) = tokio::io::split(tls);
        let (tx, mut rx) = mpsc::channel::<(BlockHeader, Vec<u8>)>(4);
        let (free_tx, free_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let node = self.clone();
        let t2 = t.clone();
        let worker = tokio::task::spawn_blocking(move || -> Result<(), String> {
            // Blocking-pool threads are reused: release this stream's write-behind queue
            // (and the files it holds open) however the loop ends.
            #[cfg(target_os = "linux")]
            struct ClearWriteBehind;
            #[cfg(target_os = "linux")]
            impl Drop for ClearWriteBehind {
                fn drop(&mut self) {
                    crate::util::write_behind::clear();
                }
            }
            #[cfg(target_os = "linux")]
            let _clear = ClearWriteBehind;
            while let Some((h, buf)) = rx.blocking_recv() {
                let r = node.store_block(&t2, &inc, &h, &buf);
                let _ = free_tx.send(buf);
                match r {
                    Ok(()) => {}
                    Err(BlockError::Hash(f, b)) => tracing::warn!("hash mismatch file {f} block {b}; will be re-requested"),
                    Err(BlockError::Protocol(p)) => return Err(p.to_string()),
                    Err(BlockError::Io(e)) => tracing::warn!("write error: {e}"),
                }
            }
            Ok(())
        });
        let mut reason = String::new();
        loop {
            let mut buf = free_rx.try_recv().unwrap_or_default();
            let r = tokio::select! {
                _ = cancel.cancelled() => {
                    reason = "cancelled".into();
                    break;
                }
                r = tokio::time::timeout(Duration::from_secs(30), read_frame(&mut rd, &mut buf, true)) => r,
            };
            match r {
                Ok(Ok(Frame::Data(h))) => {
                    if tx.send((h, buf)).await.is_err() {
                        reason = "writer stopped".into();
                        break;
                    }
                }
                Ok(Ok(Frame::Control(Msg::Bye))) => break,
                Ok(Ok(Frame::Control(_))) => {
                    reason = "unexpected control message on data stream".into();
                    break;
                }
                Ok(Err(ProtoError::Closed)) => break,
                Ok(Err(e)) => {
                    reason = e.to_string();
                    break;
                }
                Err(_) => {
                    // Idle while paused is fine; keep waiting unless the transfer ended.
                    if t.st.lock().unwrap().state.is_finished() {
                        break;
                    }
                }
            }
        }
        drop(tx);
        match worker.await {
            Ok(Err(e)) => tracing::warn!("data stream protocol error: {e}"),
            _ if !reason.is_empty() => tracing::debug!("data stream ended: {reason}"),
            _ => {}
        }
    }

    /// Mark `file` failed on this side with the real error, tell the sender, and complete
    /// the transfer if nothing else is outstanding. Runs on a blocking thread.
    pub(super) fn fail_file_blocking(&self, t: &Arc<InTx>, inc: &Arc<Mutex<Incoming>>, file: u32, error: String) {
        let (newly, complete) = {
            let mut g = inc.lock().unwrap();
            (g.fail_file(file, &error).is_some(), g.is_complete())
        };
        if newly {
            tracing::warn!("cannot store file {file} of {:?}: {error}", t.id);
            self.send_from_blocking(&t.peer, Msg::FileFailed { transfer: t.id, file, error });
        }
        if complete && self.complete_incoming(t) {
            self.send_from_blocking(&t.peer, Msg::TransferComplete { transfer: t.id });
        }
    }

    /// Verify and write one block; finalise its file when complete. Runs on the stream's
    /// blocking writer thread. The `Incoming` lock is only held for bookkeeping: hashing,
    /// writing and finalising (re-read, fsync, rename) happen outside it.
    pub(super) fn store_block(&self, t: &Arc<InTx>, inc: &Arc<Mutex<Incoming>>, h: &BlockHeader, data: &[u8]) -> Result<(), BlockError> {
        if t.st.lock().unwrap().state.is_finished() {
            return Ok(());
        }
        let begun = inc.lock().unwrap().begin_block(h);
        let f = match begun {
            Ok(Some(f)) => f,
            Ok(None) => return Ok(()),
            Err(BlockError::Io(e)) => {
                // Opening or sizing the .part file failed (EMFILE, EACCES, disk full, ...).
                self.fail_file_blocking(t, inc, h.file, format!("cannot write the file: {e}"));
                return Err(BlockError::Io(e));
            }
            Err(e) => return Err(e),
        };
        if let Err(e) = receiver::verify_block(h, data) {
            t.hash_failures.fetch_add(1, Ordering::Relaxed);
            return Err(e);
        }
        let bs = inc.lock().unwrap().block_size as u64;
        if let Err(e) = crate::util::write_all_at(&f, data, h.block * bs) {
            self.fail_file_blocking(t, inc, h.file, e.to_string());
            return Err(BlockError::Io(e));
        }
        #[cfg(target_os = "linux")]
        crate::util::write_behind::after_write(&f, h.block * bs, data.len() as u64);
        drop(f);
        let outcome = inc.lock().unwrap().complete_block(h);
        let BlockOutcome::FileComplete(file) = outcome else { return Ok(()) };
        let job = inc.lock().unwrap().begin_finalize(file);
        let r = match job {
            Ok(job) => job.run(),
            Err(e) => Err(FinalizeError::Other(e)),
        };
        inc.lock().unwrap().end_finalize(file, &r);
        match r {
            Ok(_) => {
                self.send_from_blocking(&t.peer, Msg::FileDone { transfer: t.id, file });
                let complete = inc.lock().unwrap().is_complete();
                if complete && self.complete_incoming(t) {
                    self.send_from_blocking(&t.peer, Msg::TransferComplete { transfer: t.id });
                }
            }
            Err(FinalizeError::Verify(b)) => {
                t.hash_failures.fetch_add(1, Ordering::Relaxed);
                tracing::warn!("file {file}: verification failed at block {b}; file will be re-sent");
            }
            Err(FinalizeError::Other(e)) => self.fail_file_blocking(t, inc, file, e),
        }
        Ok(())
    }

    /// The sender has written every block. Wait until all data streams of the transfer
    /// have drained into the files (no fixed grace period: a slow disk just takes longer;
    /// only [`DRAIN_STALL_TIMEOUT`] without any progress gives up waiting), then ask for
    /// whatever is still missing, or fail with the real reason after
    /// [`MAX_RESEND_ROUNDS`].
    pub(super) async fn on_sender_done(self, id: TransferId, peer: DeviceId) {
        let Some(t) = self.inner.incoming.lock().unwrap().get(&id).cloned() else { return };
        if t.peer != peer {
            return;
        }
        let Some(inc) = t.inc.get().cloned() else { return };
        if t.draining.swap(true, Ordering::SeqCst) {
            return;
        }
        struct Clear<'a>(&'a AtomicBool);
        impl Drop for Clear<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _clear = Clear(&t.draining);
        let done = |t: &InTx| inc.lock().unwrap().is_complete() || t.st.lock().unwrap().state.is_finished();
        let mut progress = (inc.lock().unwrap().bytes_done, Instant::now());
        loop {
            if done(&t) {
                return;
            }
            let ended = t.stream_ended.notified();
            if t.active_streams.load(Ordering::SeqCst) == 0 {
                break;
            }
            let b = inc.lock().unwrap().bytes_done;
            if b != progress.0 {
                progress = (b, Instant::now());
            } else if progress.1.elapsed() > DRAIN_STALL_TIMEOUT {
                tracing::warn!("transfer {id:?}: data streams made no progress for {DRAIN_STALL_TIMEOUT:?} after SenderDone");
                break;
            }
            let _ = tokio::time::timeout(Duration::from_millis(250), ended).await;
        }
        if done(&t) {
            return;
        }
        let round = {
            let mut s = t.st.lock().unwrap();
            if !matches!(s.state, TransferState::Active | TransferState::Paused { .. }) {
                return;
            }
            s.resend_rounds += 1;
            s.resend_rounds
        };
        if round > MAX_RESEND_ROUNDS {
            let missing = inc.lock().unwrap().missing_blocks();
            let bad = t.hash_failures.load(Ordering::Relaxed);
            let msg = if bad > 0 {
                format!(
                    "{missing} block(s) still missing after {MAX_RESEND_ROUNDS} resend rounds; {bad} received block(s) failed hash verification"
                )
            } else {
                format!("{missing} block(s) never arrived from the sender after {MAX_RESEND_ROUNDS} resend rounds")
            };
            tracing::warn!("transfer {id:?}: {msg}");
            self.send_to(&t.peer, Msg::Cancel { transfer: id, reason: msg.clone() }).await;
            self.finish_incoming(&t, TransferState::Failed(msg));
            return;
        }
        tracing::info!("transfer {id:?}: blocks missing after SenderDone; requesting resend (round {round})");
        self.reaccept(&t, &inc).await;
    }

    /// Mark an incoming transfer complete locally. Returns false if it had already
    /// finished; otherwise the caller must send `TransferComplete` (reliably).
    pub(super) fn complete_incoming(&self, t: &Arc<InTx>) -> bool {
        if t.st.lock().unwrap().state.is_finished() {
            return false;
        }
        if let Some(inc) = t.inc.get() {
            inc.lock().unwrap().cleanup();
        }
        self.finish_incoming(t, TransferState::Completed)
    }

    /// Move an incoming transfer to a final state. Returns false if it had already finished.
    pub(super) fn finish_incoming(&self, t: &Arc<InTx>, state: TransferState) -> bool {
        let rate = {
            let mut s = t.st.lock().unwrap();
            if s.state.is_finished() {
                return false;
            }
            s.state = state.clone();
            s.pending = None;
            s.orphaned = None;
            s.finished_ms = now_unix_ms();
            s.rate.rate()
        };
        if state != TransferState::Completed {
            // Stop receiving data. A completed transfer's streams end on their own `Bye`.
            t.cancel_streams();
        }
        let inc = t.inc.get().cloned();
        let (files, bytes, location, started) = match &inc {
            Some(i) => {
                let mut g = i.lock().unwrap();
                if matches!(state, TransferState::Cancelled | TransferState::Rejected(_) | TransferState::Failed(_)) {
                    g.cleanup();
                }
                (g.done_files(), g.bytes_done, g.display_location(), g.started_ms)
            }
            None => (0, 0, String::new(), now_unix_ms()),
        };
        let elapsed = (now_unix_ms().saturating_sub(started)) as f64 / 1000.0;
        self.record_history(HistoryEntry {
            transfer: t.id.to_hex(),
            direction: history::Direction::Incoming,
            peer_name: t.peer_name.clone(),
            peer_id: t.peer.to_hex(),
            started_ms: started,
            finished_ms: now_unix_ms(),
            files,
            bytes,
            outcome: outcome_of(&state),
            avg_rate: if elapsed > 0.0 && state == TransferState::Completed { bytes as f64 / elapsed } else { rate },
            location,
            message: state.label(),
        });
        self.emit(NodeEvent::TransferFinished { transfer: t.id, direction: Direction::Incoming, state, peer_name: t.peer_name.clone() });
        true
    }
}
