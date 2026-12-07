//! End-to-end tests over loopback TCP (no Thunderbolt hardware required).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tshare_core::config::{NetworkMode, Paths, Settings};
use tshare_core::pathsafe::ConflictPolicy;
use tshare_core::{Node, NodeEvent, NodeOptions, TransferId, TransferState};

struct Peer {
    node: Node,
    _home: tempfile::TempDir,
    dl: PathBuf,
}

async fn start(name: &str, tweak: impl FnOnce(&mut Settings)) -> Peer {
    let home = tempfile::tempdir().unwrap();
    let dl = home.path().join("downloads");
    let mut s = Settings {
        device_name: name.into(),
        download_dir: dl.clone(),
        network_mode: NetworkMode::AllInterfaces,
        block_size: 256 * 1024,
        streams: 3,
        auto_accept_trusted: true,
        ..Default::default()
    };
    tweak(&mut s);
    let opts = NodeOptions { paths: Paths::at(home.path()), listen: true, port: Some(0), discovery: false, settings: Some(s) };
    let node = Node::start(opts).await.unwrap();
    Peer { node, _home: home, dl }
}

fn addr(p: &Peer) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], p.node.listen_port().unwrap()))
}

/// Pair a -> b, confirming on both sides.
async fn pair(a: &Peer, b: &Peer) {
    let mut ea = a.node.subscribe();
    let mut eb = b.node.subscribe();
    let id_b = a.node.pair_addr(addr(b)).await.unwrap();
    let id_a = a.node.device_id();
    let mut code_a = None;
    let mut code_b = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while code_a.is_none() || code_b.is_none() {
        tokio::select! {
            Ok(e) = ea.recv() => if let NodeEvent::PairingPrompt { code, .. } = e { code_a = Some(code) },
            Ok(e) = eb.recv() => if let NodeEvent::PairingPrompt { code, .. } = e { code_b = Some(code) },
            _ = tokio::time::sleep_until(deadline) => panic!("no pairing prompt"),
        }
    }
    assert_eq!(code_a, code_b, "both sides must show the same code");
    b.node.confirm_pairing(id_a, true).await;
    a.node.confirm_pairing(id_b, true).await;
    wait_for(|| a.node.trusted_devices().iter().any(|t| t.id == id_b) && b.node.trusted_devices().iter().any(|t| t.id == id_a), 10).await;
}

async fn wait_for(mut f: impl FnMut() -> bool, secs: u64) {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    while !f() {
        assert!(std::time::Instant::now() < deadline, "condition not met in {secs}s");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_state(n: &Node, id: TransferId, secs: u64) -> TransferState {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(t) = n.transfer(&id) {
            if t.state.is_finished() {
                return t.state;
            }
        }
        assert!(std::time::Instant::now() < deadline, "transfer did not finish: {:?}", n.transfer(&id));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn pseudo(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

fn tree_eq(a: &Path, b: &Path) {
    let mut fa: Vec<_> = walk(a);
    let mut fb: Vec<_> = walk(b);
    fa.sort();
    fb.sort();
    assert_eq!(fa.iter().map(|x| &x.0).collect::<Vec<_>>(), fb.iter().map(|x| &x.0).collect::<Vec<_>>());
    for ((p, ha), (_, hb)) in fa.iter().zip(fb.iter()) {
        assert_eq!(ha, hb, "content differs: {p}");
    }
}

fn walk(root: &Path) -> Vec<(String, String)> {
    let mut out = vec![];
    fn rec(base: &Path, d: &Path, out: &mut Vec<(String, String)>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            if p.is_dir() {
                out.push((rel + "/", String::new()));
                rec(base, &p, out);
            } else {
                out.push((rel, blake3::hash(&std::fs::read(&p).unwrap()).to_hex().to_string()));
            }
        }
    }
    rec(root, root, &mut out);
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pairing_required_and_directory_transfer() {
    let a = start("alpha", |_| {}).await;
    let b = start("beta", |_| {}).await;

    // Unpaired send is refused locally.
    let src = tempfile::tempdir().unwrap();
    let id_b = a.node.connect(addr(&b)).await.unwrap();
    assert!(a.node.send(id_b, vec![src.path().to_path_buf()]).await.is_err());

    pair(&a, &b).await;

    // Directory with nested folders, empty dir, empty file, small and multi-block files.
    let root = src.path().join("Project");
    std::fs::create_dir_all(root.join("deep/er/est")).unwrap();
    std::fs::create_dir_all(root.join("empty")).unwrap();
    std::fs::write(root.join("zero.bin"), b"").unwrap();
    std::fs::write(root.join("deep/small.txt"), b"hello").unwrap();
    std::fs::write(root.join("deep/er/est/big.bin"), pseudo(3 * 256 * 1024 + 777, 1)).unwrap();
    for i in 0..300 {
        std::fs::write(root.join(format!("deep/er/f{i:03}.dat")), pseudo(100 + i * 13, i as u64)).unwrap();
    }
    let single = src.path().join("single file.iso");
    std::fs::write(&single, pseudo(1_000_000, 99)).unwrap();

    let id = a.node.send(id_b, vec![root.clone(), single.clone()]).await.unwrap();
    assert_eq!(wait_state(&a.node, id, 60).await, TransferState::Completed);
    assert_eq!(wait_state(&b.node, id, 60).await, TransferState::Completed);
    tree_eq(&root, &b.dl.join("Project"));
    assert_eq!(std::fs::read(b.dl.join("single file.iso")).unwrap(), std::fs::read(&single).unwrap());
    assert!(!b.dl.join(".tshare-partial").exists(), "partial data cleaned up");
    let info = a.node.transfer(&id).unwrap();
    assert_eq!(info.done_bytes, info.total_bytes);
    assert_eq!(info.done_files, info.total_files);

    // Second send of the same folder: default Rename policy -> "Project (1)".
    let id2 = a.node.send(id_b, vec![root.clone()]).await.unwrap();
    assert_eq!(wait_state(&b.node, id2, 60).await, TransferState::Completed);
    tree_eq(&root, &b.dl.join("Project (1)"));

    // History recorded on both sides.
    assert!(a.node.history().iter().any(|h| h.transfer == id.to_hex()));
    assert!(b.node.history().iter().any(|h| h.transfer == id.to_hex()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bidirectional_and_concurrent() {
    let a = start("alpha", |_| {}).await;
    let b = start("beta", |_| {}).await;
    pair(&a, &b).await;
    let id_b = b.node.device_id();
    let id_a = a.node.device_id();
    let src = tempfile::tempdir().unwrap();
    let mut ids = vec![];
    for i in 0..3 {
        let p = src.path().join(format!("a_to_b_{i}.bin"));
        std::fs::write(&p, pseudo(700_000 + i * 1000, i as u64)).unwrap();
        ids.push((a.node.send(id_b, vec![p]).await.unwrap(), true));
        let q = src.path().join(format!("b_to_a_{i}.bin"));
        std::fs::write(&q, pseudo(500_000 + i * 1000, 100 + i as u64)).unwrap();
        ids.push((b.node.send(id_a, vec![q]).await.unwrap(), false));
    }
    for (id, ab) in &ids {
        let (s, r) = if *ab { (&a, &b) } else { (&b, &a) };
        assert_eq!(wait_state(&s.node, *id, 60).await, TransferState::Completed);
        assert_eq!(wait_state(&r.node, *id, 60).await, TransferState::Completed);
    }
    for i in 0..3 {
        assert_eq!(
            std::fs::read(b.dl.join(format!("a_to_b_{i}.bin"))).unwrap(),
            std::fs::read(src.path().join(format!("a_to_b_{i}.bin"))).unwrap()
        );
        assert_eq!(
            std::fs::read(a.dl.join(format!("b_to_a_{i}.bin"))).unwrap(),
            std::fs::read(src.path().join(format!("b_to_a_{i}.bin"))).unwrap()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn approval_reject_and_cancel() {
    let a = start("alpha", |_| {}).await;
    let b = start("beta", |s| s.auto_accept_trusted = false).await;
    pair(&a, &b).await;
    let id_b = b.node.device_id();
    let src = tempfile::tempdir().unwrap();
    let p = src.path().join("x.bin");
    std::fs::write(&p, pseudo(10_000, 5)).unwrap();

    // Rejected by receiver.
    let id = a.node.send(id_b, vec![p.clone()]).await.unwrap();
    wait_for(|| b.node.transfer(&id).is_some_and(|t| t.state == TransferState::AwaitingApproval), 10).await;
    b.node.reject_incoming(id).await;
    assert!(matches!(wait_state(&a.node, id, 10).await, TransferState::Rejected(_)));

    // Accepted into a custom folder.
    let id = a.node.send(id_b, vec![p.clone()]).await.unwrap();
    wait_for(|| b.node.transfer(&id).is_some_and(|t| t.state == TransferState::AwaitingApproval), 10).await;
    let custom = src.path().join("custom-dest");
    b.node.accept_incoming(id, Some(custom.clone())).await.unwrap();
    assert_eq!(wait_state(&a.node, id, 20).await, TransferState::Completed);
    assert_eq!(std::fs::read(custom.join("x.bin")).unwrap(), std::fs::read(&p).unwrap());

    // Cancelled by the sender while awaiting approval.
    let id = a.node.send(id_b, vec![p.clone()]).await.unwrap();
    wait_for(|| b.node.transfer(&id).is_some(), 10).await;
    a.node.cancel(id).await.unwrap();
    assert_eq!(wait_state(&b.node, id, 10).await, TransferState::Cancelled);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_resume_and_interruption_recovery() {
    let a = start("alpha", |s| {
        s.block_size = 64 * 1024;
        s.streams = 2;
    })
    .await;
    let b = start("beta", |_| {}).await;
    pair(&a, &b).await;
    let id_b = b.node.device_id();
    let src = tempfile::tempdir().unwrap();
    let p = src.path().join("large.bin");
    let data = pseudo(48 * 1024 * 1024, 42);
    std::fs::write(&p, &data).unwrap();

    let id = a.node.send(id_b, vec![p.clone()]).await.unwrap();
    wait_for(|| a.node.transfer(&id).is_some_and(|t| t.done_bytes > 0), 20).await;
    a.node.pause(id).await.unwrap();
    wait_for(|| b.node.transfer(&id).is_some_and(|t| matches!(t.state, TransferState::Paused { remote: true, .. })), 10).await;
    let paused_at = b.node.transfer(&id).unwrap().done_bytes;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let later = b.node.transfer(&id).unwrap().done_bytes;
    // A few in-flight blocks may land right after the pause; then progress stops.
    assert!(later - paused_at <= 16 * 64 * 1024, "kept transferring while paused");
    a.node.resume(id).await.unwrap();
    wait_for(|| b.node.transfer(&id).is_some_and(|t| t.done_bytes > later), 20).await;

    // Simulate cable disconnection: drop the control connection mid-transfer.
    a.node.disconnect(&id_b);
    wait_for(|| a.node.transfer(&id).is_some_and(|t| t.state == TransferState::Interrupted || t.state.is_finished()), 10).await;
    // Auto-resume reconnects and finishes from the partial state.
    assert_eq!(wait_state(&a.node, id, 120).await, TransferState::Completed);
    assert_eq!(wait_state(&b.node, id, 120).await, TransferState::Completed);
    assert_eq!(blake3::hash(&std::fs::read(b.dl.join("large.bin")).unwrap()), blake3::hash(&data));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_restart_resumes_from_disk() {
    let a = start("alpha", |s| {
        s.block_size = 64 * 1024;
        s.streams = 1;
    })
    .await;
    let home_b = tempfile::tempdir().unwrap();
    let dl_b = home_b.path().join("dl");
    let mk_b = || NodeOptions {
        paths: Paths::at(home_b.path()),
        listen: true,
        port: Some(0),
        discovery: false,
        settings: Some(Settings {
            device_name: "beta".into(),
            download_dir: dl_b.clone(),
            network_mode: NetworkMode::AllInterfaces,
            auto_accept_trusted: true,
            conflict_policy: ConflictPolicy::Rename,
            ..Default::default()
        }),
    };
    let b1 = Peer { node: Node::start(mk_b()).await.unwrap(), _home: tempfile::tempdir().unwrap(), dl: dl_b.clone() };
    pair(&a, &b1).await;
    let id_b = b1.node.device_id();
    let src = tempfile::tempdir().unwrap();
    let p = src.path().join("resume.bin");
    let data = pseudo(32 * 1024 * 1024, 7);
    std::fs::write(&p, &data).unwrap();
    let id = a.node.send(id_b, vec![p.clone()]).await.unwrap();
    wait_for(|| b1.node.transfer(&id).is_some_and(|t| t.done_bytes > 4 * 1024 * 1024), 30).await;
    // "Crash" the receiver: stop it, then start a new instance on the same home dir.
    b1.node.shutdown();
    drop(b1);
    wait_for(|| a.node.transfer(&id).is_some_and(|t| t.state == TransferState::Interrupted), 15).await;
    let b2 = Node::start(mk_b()).await.unwrap();
    assert_eq!(b2.device_id(), id_b, "identity persists");
    let restored = b2.transfer(&id).expect("interrupted transfer restored from disk");
    assert!(restored.done_bytes > 0);
    let port = b2.listen_port().unwrap();
    a.node.connect(SocketAddr::from(([127, 0, 0, 1], port))).await.unwrap();
    assert_eq!(wait_state(&a.node, id, 120).await, TransferState::Completed);
    assert_eq!(wait_state(&b2, id, 120).await, TransferState::Completed);
    assert_eq!(blake3::hash(&std::fs::read(dl_b.join("resume.bin")).unwrap()), blake3::hash(&data));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_pair_on_connect() {
    // Loopback is not a Thunderbolt link: default auto_pair must NOT trust it.
    let a = start("alpha", |_| {}).await;
    let b = start("beta", |_| {}).await;
    let id_b = a.node.connect(addr(&b)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(a.node.trusted_devices().is_empty() && b.node.trusted_devices().is_empty());

    // With auto_pair_any_network on both sides, connecting is enough to send.
    let c = start("gamma", |s| s.auto_pair_any_network = true).await;
    let d = start("delta", |s| s.auto_pair_any_network = true).await;
    let src = tempfile::tempdir().unwrap();
    let p = src.path().join("auto.bin");
    std::fs::write(&p, pseudo(300_000, 3)).unwrap();
    let id = c.node.send_to_addr(addr(&d), vec![p.clone()]).await.unwrap();
    assert_eq!(wait_state(&c.node, id, 30).await, TransferState::Completed);
    assert_eq!(std::fs::read(d.dl.join("auto.bin")).unwrap(), std::fs::read(&p).unwrap());
    assert!(c.node.trusted_devices().iter().any(|t| t.id == d.node.device_id()));
    assert!(d.node.trusted_devices().iter().any(|t| t.id == c.node.device_id()));
    let _ = id_b;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn link_speed_test() {
    let a = start("alpha", |_| {}).await;
    let b = start("beta", |_| {}).await;
    // Unpaired: refused.
    let id_b = a.node.connect(addr(&b)).await.unwrap();
    assert!(a.node.speed_test(id_b, 1, 2).await.is_err());
    pair(&a, &b).await;
    let mut ev = a.node.subscribe();
    let r = a.node.speed_test(id_b, 1, 2).await.unwrap();
    assert!(r.upload_bps > 1e6 && r.download_bps > 1e6, "{r:?}");
    assert!(r.latency_ms >= 0.0 && r.latency_ms < 1000.0);
    // Progress events were emitted, ending in Done.
    let mut phases = vec![];
    while let Ok(e) = ev.try_recv() {
        if let NodeEvent::SpeedTest { phase, .. } = e {
            phases.push(phase);
        }
    }
    use tshare_core::speedtest::SpeedPhase;
    assert!(phases.contains(&SpeedPhase::Upload) && phases.contains(&SpeedPhase::Download));
    assert_eq!(phases.last(), Some(&SpeedPhase::Done));
    // Concurrent tests are rejected, a later one works again.
    let r2 = a.node.speed_test(id_b, 1, 1).await.unwrap();
    assert!(r2.upload_bps > 0.0);
}

/// Regression: the sender reports `FileFailed` for the last outstanding file (an
/// unreadable source). Completing the incoming transfer from that path used to re-lock a
/// mutex still held by an `if let` scrutinee and deadlock the receiver.
#[cfg(unix)]
#[test]
fn file_failed_for_last_file_completes_without_deadlock() {
    use std::os::unix::fs::PermissionsExt;
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    // Run on a detached thread so a deadlock fails the test instead of hanging it.
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
        rt.block_on(async {
            let a = start("alpha", |_| {}).await;
            let b = start("beta", |_| {}).await;
            pair(&a, &b).await;
            let src = tempfile::tempdir().unwrap();
            let dir = src.path().join("folder");
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("ok.bin"), vec![1u8; 10]).unwrap();
            std::fs::write(dir.join("bad.bin"), vec![2u8; 100_000]).unwrap();
            std::fs::set_permissions(dir.join("bad.bin"), std::fs::Permissions::from_mode(0o000)).unwrap();
            if std::fs::File::open(dir.join("bad.bin")).is_ok() {
                // Running as root: permissions do not make the file unreadable.
                done_tx.send(Ok(())).unwrap();
                return;
            }
            let id = a.node.send(b.node.device_id(), vec![dir.clone()]).await.unwrap();
            let sa = wait_state(&a.node, id, 20).await;
            let sb = wait_state(&b.node, id, 20).await;
            let ia = a.node.transfer(&id).unwrap();
            let ib = b.node.transfer(&id).unwrap();
            let r = (|| {
                if sa != TransferState::Completed || sb != TransferState::Completed {
                    return Err(format!("states: sender {sa:?}, receiver {sb:?}"));
                }
                // Accounting: one file done, one failed, never more than the total.
                if (ia.done_files, ia.failed_files, ia.total_files) != (1, 1, 2) {
                    return Err(format!("sender counts {ia:?}"));
                }
                if (ib.done_files, ib.failed_files, ib.total_files) != (1, 1, 2) {
                    return Err(format!("receiver counts {ib:?}"));
                }
                if std::fs::read(b.dl.join("folder/ok.bin")).ok() != Some(vec![1u8; 10]) || b.dl.join("folder/bad.bin").exists() {
                    return Err("received tree is wrong".into());
                }
                Ok(())
            })();
            done_tx.send(r).unwrap();
        });
    });
    match done_rx.recv_timeout(Duration::from_secs(60)) {
        Ok(r) => r.unwrap(),
        Err(_) => panic!("receiver deadlocked (no result within 60 s)"),
    }
}

/// More than 16 data streams in total (2 × 8 held open, then a third transfer with 8
/// more) must not block new connections: the handshake slot is released after the
/// handshake, not held for the whole data session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_data_streams_do_not_block_new_connections() {
    let a = start("alpha", |s| {
        s.streams = 8;
        s.block_size = 64 * 1024;
    })
    .await;
    let b = start("beta", |s| s.auto_accept_trusted = false).await;
    pair(&a, &b).await;
    let id_b = b.node.device_id();
    let src = tempfile::tempdir().unwrap();
    let mut ids = vec![];
    for i in 0..3u64 {
        let p = src.path().join(format!("s{i}.bin"));
        std::fs::write(&p, pseudo(2 * 1024 * 1024 + i as usize, i)).unwrap();
        let id = a.node.send(id_b, vec![p]).await.unwrap();
        wait_for(|| b.node.transfer(&id).is_some_and(|t| t.state == TransferState::AwaitingApproval), 10).await;
        ids.push(id);
    }
    // Hold 16 data streams open: pause before accepting, so each stream connects and idles.
    for id in &ids[..2] {
        a.node.pause(*id).await.unwrap();
        wait_for(|| b.node.transfer(id).is_some_and(|t| matches!(t.state, TransferState::AwaitingApproval)), 5).await;
        b.node.accept_incoming(*id, None).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(700)).await;
    // A new control connection from an unrelated device still gets through.
    let c = start("gamma", |_| {}).await;
    let r = tokio::time::timeout(Duration::from_secs(10), c.node.connect(addr(&b))).await;
    if !matches!(r, Ok(Ok(_))) {
        // Stop the paused senders first so the runtime can shut down instead of hanging.
        a.node.shutdown();
        b.node.shutdown();
        panic!("new connection blocked by open data streams: {r:?}");
    }
    // A third transfer adds 8 more streams (24 in total) and everything completes.
    b.node.accept_incoming(ids[2], None).await.unwrap();
    for id in &ids[..2] {
        a.node.resume(*id).await.unwrap();
    }
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(wait_state(&a.node, *id, 60).await, TransferState::Completed);
        assert_eq!(wait_state(&b.node, *id, 60).await, TransferState::Completed);
        assert_eq!(std::fs::read(b.dl.join(format!("s{i}.bin"))).unwrap(), std::fs::read(src.path().join(format!("s{i}.bin"))).unwrap());
    }
}

/// A send whose connection attempt fails leaves no transfer behind that auto-resume
/// could pick up later (pressing Send again would otherwise create duplicates).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_send_leaves_nothing_behind() {
    let a = start("alpha", |_| {}).await;
    let b = start("beta", |_| {}).await;
    pair(&a, &b).await;
    let id_b = b.node.device_id();
    b.node.shutdown();
    wait_for(|| !a.node.is_connected(&id_b), 10).await;
    let src = tempfile::tempdir().unwrap();
    let p = src.path().join("x.bin");
    std::fs::write(&p, b"payload").unwrap();
    assert!(a.node.send(id_b, vec![p]).await.is_err());
    assert!(a.node.transfers().is_empty());
    let saved = a.node.paths().outgoing_dir();
    assert!(std::fs::read_dir(&saved).map(|mut d| d.next().is_none()).unwrap_or(true), "outgoing state persisted");
    // Nothing reappears through the auto-resume loop either.
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert!(a.node.transfers().is_empty());
}

/// Forgetting a device interrupts its transfers, reports the disconnect, and keeps
/// auto-pair from silently trusting it again; pairing with the code still works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forget_device_interrupts_and_blocks_auto_pair() {
    let a = start("alpha", |s| {
        s.auto_pair_any_network = true;
        s.block_size = 64 * 1024;
    })
    .await;
    let b = start("beta", |s| {
        s.auto_pair_any_network = true;
        s.auto_accept_trusted = false;
    })
    .await;
    let id_a = a.node.device_id();
    let id_b = a.node.connect(addr(&b)).await.unwrap();
    wait_for(|| b.node.trusted_devices().iter().any(|t| t.id == id_a), 10).await;
    let src = tempfile::tempdir().unwrap();
    let p = src.path().join("f.bin");
    std::fs::write(&p, pseudo(4 * 1024 * 1024, 11)).unwrap();
    let id = a.node.send(id_b, vec![p.clone()]).await.unwrap();
    wait_for(|| b.node.transfer(&id).is_some_and(|t| t.state == TransferState::AwaitingApproval), 10).await;
    a.node.pause(id).await.unwrap();
    b.node.accept_incoming(id, None).await.unwrap();
    wait_for(|| a.node.transfer(&id).is_some_and(|t| t.state == TransferState::Paused { local: true, remote: false }), 10).await;
    wait_for(|| b.node.transfer(&id).is_some_and(|t| matches!(t.state, TransferState::Active | TransferState::Paused { .. })), 10).await;

    let mut ev = b.node.subscribe();
    assert!(b.node.forget_device(&id_a));
    let mut saw_disconnect = false;
    while let Ok(e) = ev.try_recv() {
        saw_disconnect |= matches!(e, NodeEvent::Disconnected { peer, .. } if peer == id_a);
    }
    assert!(saw_disconnect, "Disconnected not emitted");
    assert_eq!(b.node.transfer(&id).unwrap().state, TransferState::Interrupted);
    assert!(!b.node.is_connected(&id_a));
    wait_for(|| a.node.transfer(&id).is_some_and(|t| t.state != TransferState::Paused { local: true, remote: false }), 10).await;

    // `a` still trusts `b` and reconnects to resume; `b` must not auto-pair it again,
    // so the resumed offer is refused as unpaired.
    let ra = wait_state(&a.node, id, 20).await;
    assert!(matches!(ra, TransferState::Rejected(_)), "{ra:?}");
    assert!(!b.node.trusted_devices().iter().any(|t| t.id == id_a), "forgotten device was auto-paired again");

    // Explicit pairing with the code works and lifts the block.
    pair(&a, &b).await;
    let q = src.path().join("g.bin");
    std::fs::write(&q, pseudo(100_000, 12)).unwrap();
    let id2 = a.node.send(id_b, vec![q.clone()]).await.unwrap();
    wait_for(|| b.node.transfer(&id2).is_some_and(|t| t.state == TransferState::AwaitingApproval), 10).await;
    b.node.accept_incoming(id2, None).await.unwrap();
    assert_eq!(wait_state(&b.node, id2, 20).await, TransferState::Completed);
    assert_eq!(std::fs::read(b.dl.join("g.bin")).unwrap(), std::fs::read(&q).unwrap());
}

/// A brief control disconnect while the receiver's approval prompt is open does not
/// cancel the offer: the sender's re-offer reattaches to the same prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn approval_prompt_survives_reconnect() {
    let a = start("alpha", |_| {}).await;
    let b = start("beta", |s| s.auto_accept_trusted = false).await;
    pair(&a, &b).await;
    let id_b = b.node.device_id();
    let src = tempfile::tempdir().unwrap();
    let p = src.path().join("x.bin");
    std::fs::write(&p, pseudo(300_000, 8)).unwrap();
    let id = a.node.send(id_b, vec![p.clone()]).await.unwrap();
    wait_for(|| b.node.transfer(&id).is_some_and(|t| t.state == TransferState::AwaitingApproval), 10).await;
    a.node.disconnect(&id_b);
    wait_for(|| a.node.transfer(&id).is_some_and(|t| t.state == TransferState::Interrupted), 10).await;
    // Reconnect + re-offer (auto-resume runs every 3 s).
    wait_for(|| a.node.is_connected(&id_b) && a.node.transfer(&id).is_some_and(|t| t.state == TransferState::Offered), 15).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(b.node.transfer(&id).unwrap().state, TransferState::AwaitingApproval);
    b.node.accept_incoming(id, None).await.unwrap();
    assert_eq!(wait_state(&a.node, id, 20).await, TransferState::Completed);
    assert_eq!(wait_state(&b.node, id, 20).await, TransferState::Completed);
    assert_eq!(std::fs::read(b.dl.join("x.bin")).unwrap(), std::fs::read(&p).unwrap());
}
