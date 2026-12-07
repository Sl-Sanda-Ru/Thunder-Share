//! Pairing: numeric-comparison code flow and its rate limits.

use super::*;

impl Node {
    // ------------------------------------------------------------------ pairing

    /// Start pairing with a peer (connecting first if needed). The pairing code is
    /// delivered through [`NodeEvent::PairingPrompt`]; answer with [`Node::confirm_pairing`].
    pub async fn pair(&self, peer: DeviceId) -> Result<(), NodeError> {
        if self.conn(&peer).is_none() {
            self.connect_peer(peer, None).await?;
        }
        let c = self.conn(&peer).ok_or_else(|| NodeError::Msg("not connected".into()))?;
        self.inner.pairing.lock().unwrap().insert(peer, PairState::default());
        c.tx.send(Msg::PairRequest).await.map_err(|_| NodeError::Msg("connection closed".into()))?;
        self.emit(NodeEvent::PairingPrompt { peer, name: c.name.clone(), code: c.sas.clone(), initiated_by_us: true });
        self.spawn_pairing_timeout(peer);
        Ok(())
    }

    /// Pair with a device at an address (manual connection).
    pub async fn pair_addr(&self, addr: SocketAddr) -> Result<DeviceId, NodeError> {
        let existing =
            self.inner.conns.lock().unwrap().iter().find(|(_, c)| c.remote == unmap(addr) || c.dial == Some(unmap(addr))).map(|(k, _)| *k);
        let id = match existing {
            Some(id) => id,
            None => self.connect(addr).await?,
        };
        self.pair(id).await?;
        Ok(id)
    }

    /// The user's decision after comparing pairing codes.
    pub async fn confirm_pairing(&self, peer: DeviceId, accept: bool) {
        let Some(c) = self.conn(&peer) else { return };
        let _ = c.tx.send(Msg::PairConfirm { accept }).await;
        self.on_pair_confirm(peer, &c, accept, false);
    }

    pub(super) fn spawn_pairing_timeout(&self, peer: DeviceId) {
        let node = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(PAIRING_TIMEOUT).await;
            let st = node.inner.pairing.lock().unwrap().remove(&peer);
            if st.is_some() {
                let name = node.conn(&peer).map(|c| c.name).unwrap_or_default();
                node.emit(NodeEvent::PairingResult { peer, name, ok: false, message: "pairing timed out".into() });
            }
        });
    }

    /// A peer asks to pair. At most one prompt per device is pending, and a device whose
    /// request produced a prompt that did not end in pairing (declined, timed out,
    /// disconnected) must wait [`PAIR_PROMPT_COOLDOWN`] before it can prompt again.
    pub(super) fn on_pair_request(&self, peer: DeviceId, h: &ConnHandle) {
        let in_progress = self.inner.pairing.lock().unwrap().contains_key(&peer);
        if !in_progress {
            let mut lp = self.inner.pair_prompts.lock().unwrap();
            if lp.get(&peer).is_some_and(|t| t.elapsed() < PAIR_PROMPT_COOLDOWN) {
                tracing::info!("ignoring repeated pairing request from {} ({peer})", h.name);
                return;
            }
            lp.insert(peer, Instant::now());
        }
        let fresh = {
            let mut p = self.inner.pairing.lock().unwrap();
            let fresh = !p.contains_key(&peer);
            p.entry(peer).or_default();
            fresh
        };
        if fresh {
            self.emit(NodeEvent::PairingPrompt { peer, name: h.name.clone(), code: h.sas.clone(), initiated_by_us: false });
            self.spawn_pairing_timeout(peer);
        }
    }

    pub(super) fn on_pair_confirm(&self, peer: DeviceId, h: &ConnHandle, accept: bool, remote: bool) {
        let st = {
            let mut p = self.inner.pairing.lock().unwrap();
            let Some(st) = p.get_mut(&peer) else {
                if remote && !accept {
                    return;
                }
                return;
            };
            if remote {
                st.remote = Some(accept);
            } else {
                st.local = Some(accept);
            }
            let s = *st;
            if s.local == Some(false) || s.remote == Some(false) || (s.local.is_some() && s.remote.is_some()) {
                p.remove(&peer);
            }
            s
        };
        match (st.local, st.remote) {
            (Some(true), Some(true)) => {
                self.inner.trust.lock().unwrap().add(peer, &h.name);
                self.inner.pair_prompts.lock().unwrap().remove(&peer);
                tracing::info!("paired with {} ({peer})", h.name);
                self.emit(NodeEvent::PairingResult { peer, name: h.name.clone(), ok: true, message: "paired".into() });
                self.emit(NodeEvent::PeersChanged);
            }
            (Some(false), _) => {
                self.emit(NodeEvent::PairingResult { peer, name: h.name.clone(), ok: false, message: "pairing declined".into() })
            }
            (_, Some(false)) => self.emit(NodeEvent::PairingResult {
                peer,
                name: h.name.clone(),
                ok: false,
                message: "the other device declined pairing".into(),
            }),
            _ => {}
        }
    }
}
