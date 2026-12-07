//! Malformed-input and hostile-peer tests.

use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tshare_core::config::{NetworkMode, Paths, Settings};
use tshare_core::discovery::Beacon;
use tshare_core::identity::Identity;
use tshare_core::proto::{self, Entry, EntryKind, Frame, Msg, Role};
use tshare_core::tls::{server_name, TlsContext, TlsStream};
use tshare_core::{Node, NodeOptions};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

/// Random and mutated inputs must never panic any decoder.
#[tokio::test]
async fn fuzz_decoders_do_not_panic() {
    let mut r = Rng(0x9e3779b97f4a7c15);
    let valid = proto::encode_msg(&Msg::OfferEntries {
        transfer: proto::TransferId([3; 16]),
        first_index: 0,
        entries: vec![Entry { path: "a/b".into(), kind: EntryKind::File { size: 9, mtime_ns: None, executable: false } }],
    })
    .unwrap();
    let mut buf = Vec::new();
    for i in 0..60_000u32 {
        let input = if i % 2 == 0 {
            let n = (r.next() % 300) as usize;
            r.bytes(n)
        } else {
            let mut v = valid.clone();
            for _ in 0..(1 + r.next() % 4) {
                let k = (r.next() as usize) % v.len();
                v[k] = r.next() as u8;
            }
            v
        };
        let _ = proto::decode_msg(&input);
        let _ = Beacon::decode(&input);
        let _ = proto::read_frame(&mut &input[..], &mut buf, i % 3 == 0).await;
        if let Ok(s) = std::str::from_utf8(&input) {
            let _ = tshare_core::pathsafe::validate_remote_path(s);
        }
    }
}

#[tokio::test]
async fn manifest_validation_fuzz() {
    let mut r = Rng(42);
    let parts = ["a", "..", ".", "", "b", "CON", "x:y", "\\", "/", "é", "c\0", "deep"];
    for _ in 0..20_000 {
        let n = 1 + (r.next() % 4) as usize;
        let entries: Vec<Entry> = (0..n)
            .map(|_| {
                let depth = 1 + (r.next() % 3) as usize;
                let p: Vec<&str> = (0..depth).map(|_| parts[(r.next() as usize) % parts.len()]).collect();
                Entry {
                    path: p.join("/"),
                    kind: if r.next() % 2 == 0 {
                        EntryKind::Dir
                    } else {
                        EntryKind::File { size: r.next() % 10, mtime_ns: None, executable: false }
                    },
                }
            })
            .collect();
        let total = entries.iter().map(|e| e.size()).sum();
        if let Ok(comps) = tshare_core::transfer::validate_manifest(&entries, total) {
            for c in comps {
                for part in c {
                    assert!(part != ".." && part != "." && !part.is_empty() && !part.contains('/') && !part.contains('\0'));
                }
            }
        }
    }
}

/// A peer that completes TLS but then misbehaves must not affect the node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hostile_peer_is_contained() {
    let home = tempfile::tempdir().unwrap();
    let s = Settings { network_mode: NetworkMode::AllInterfaces, download_dir: home.path().join("dl"), ..Default::default() };
    let node = Node::start(NodeOptions { paths: Paths::at(home.path()), listen: true, port: Some(0), discovery: false, settings: Some(s) })
        .await
        .unwrap();
    let addr = SocketAddr::from(([127, 0, 0, 1], node.listen_port().unwrap()));
    let evil = Identity::generate().unwrap();
    let ctx = TlsContext::new(&evil).unwrap();

    async fn open(ctx: &TlsContext, addr: SocketAddr) -> TlsStream {
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        TlsStream::Client(Box::new(ctx.connector.connect(server_name(), tcp).await.unwrap()))
    }
    let hello = |role| Msg::Hello {
        version: 1,
        min_version: 1,
        device_name: "evil".into(),
        os: "x".into(),
        app_version: "0".into(),
        listen_port: None,
        role,
    };

    // 1. Garbage instead of Hello.
    let mut t = open(&ctx, addr).await;
    let _ = t.write_all(&[0xff; 64]).await;
    // 2. Oversized frame header.
    let mut t2 = open(&ctx, addr).await;
    let _ = t2.write_all(&u32::MAX.to_le_bytes()).await;
    let _ = t2.write_all(&[1]).await;
    // 3. Data stream for a transfer that does not exist.
    let mut t3 = open(&ctx, addr).await;
    proto::write_msg(&mut t3, &hello(Role::Data { transfer: proto::TransferId([1; 16]), stream: 0 })).await.unwrap();
    let mut b = Vec::new();
    let r = tokio::time::timeout(Duration::from_secs(5), proto::read_frame(&mut t3, &mut b, false)).await.unwrap();
    assert!(matches!(r, Ok(Frame::Control(Msg::Error { .. })) | Err(_)));
    // 4. Unpaired control connection sending an offer and a data frame.
    let mut t4 = open(&ctx, addr).await;
    proto::write_msg(&mut t4, &hello(Role::Control)).await.unwrap();
    let ack = proto::read_frame(&mut t4, &mut b, false).await.unwrap();
    assert!(matches!(ack, Frame::Control(Msg::HelloAck { trusted: false, .. })));
    proto::write_msg(
        &mut t4,
        &Msg::Offer {
            transfer: proto::TransferId([2; 16]),
            total_entries: 1,
            total_bytes: 1,
            block_size: 1 << 20,
            streams: 1,
            resume: false,
        },
    )
    .await
    .unwrap();
    let rej = loop {
        match tokio::time::timeout(Duration::from_secs(5), proto::read_frame(&mut t4, &mut b, false)).await.unwrap().unwrap() {
            Frame::Control(Msg::Ping { .. }) => continue,
            f => break f,
        }
    };
    assert!(matches!(rej, Frame::Control(Msg::Reject { reason: proto::RejectReason::NotPaired, .. })));
    proto::write_block(&mut t4, &proto::BlockHeader { file: 0, block: 0, len: 1, hash: [0; 32] }, &[0]).await.unwrap();
    t4.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!node.is_connected(&evil.id), "control connection must be dropped after a protocol violation");
    assert!(node.trusted_devices().is_empty());
    assert!(node.transfers().is_empty());

    // The node still accepts well-behaved connections.
    let good = open(&ctx, addr).await;
    drop(good);
    let id = Identity::generate().unwrap();
    let ctx2 = TlsContext::new(&id).unwrap();
    let mut t5 = open(&ctx2, addr).await;
    proto::write_msg(&mut t5, &hello(Role::Control)).await.unwrap();
    assert!(matches!(proto::read_frame(&mut t5, &mut b, false).await.unwrap(), Frame::Control(Msg::HelloAck { .. })));
}

/// With the default Thunderbolt-only policy, connections arriving on other interfaces are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thunderbolt_only_refuses_other_interfaces() {
    let home = tempfile::tempdir().unwrap();
    let node = Node::start(NodeOptions {
        paths: Paths::at(home.path()),
        listen: true,
        port: Some(0),
        discovery: false,
        settings: Some(Settings::default()),
    })
    .await
    .unwrap();
    let addr = SocketAddr::from(([127, 0, 0, 1], node.listen_port().unwrap()));
    // Outgoing connects to non-Thunderbolt addresses are refused locally.
    assert!(node.connect(addr).await.is_err());
    // Incoming connection over loopback is closed before TLS.
    let ctx = TlsContext::new(&Identity::generate().unwrap()).unwrap();
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), ctx.connector.connect(server_name(), tcp)).await.unwrap();
    assert!(r.is_err());
}

/// Unpaired peers are limited: at most 8 concurrent unpaired control connections, and
/// control frames above 64 KiB close an unpaired connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unpaired_connection_limits() {
    let home = tempfile::tempdir().unwrap();
    let s = Settings { network_mode: NetworkMode::AllInterfaces, download_dir: home.path().join("dl"), ..Default::default() };
    let node = Node::start(NodeOptions { paths: Paths::at(home.path()), listen: true, port: Some(0), discovery: false, settings: Some(s) })
        .await
        .unwrap();
    let addr = SocketAddr::from(([127, 0, 0, 1], node.listen_port().unwrap()));
    let hello = Msg::Hello {
        version: 1,
        min_version: 1,
        device_name: "x".into(),
        os: "x".into(),
        app_version: "0".into(),
        listen_port: None,
        role: Role::Control,
    };
    async fn open(addr: SocketAddr) -> (Identity, TlsStream) {
        let id = Identity::generate().unwrap();
        let ctx = TlsContext::new(&id).unwrap();
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let t = TlsStream::Client(Box::new(ctx.connector.connect(server_name(), tcp).await.unwrap()));
        (id, t)
    }
    let mut b = Vec::new();
    let mut held = Vec::new();
    for _ in 0..8 {
        let (id, mut t) = open(addr).await;
        proto::write_msg(&mut t, &hello).await.unwrap();
        let r = tokio::time::timeout(Duration::from_secs(5), proto::read_frame(&mut t, &mut b, false)).await.unwrap().unwrap();
        assert!(matches!(r, Frame::Control(Msg::HelloAck { trusted: false, .. })));
        held.push((id, t));
    }
    let (_, mut ninth) = open(addr).await;
    proto::write_msg(&mut ninth, &hello).await.unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), proto::read_frame(&mut ninth, &mut b, false)).await.unwrap();
    assert!(matches!(r, Ok(Frame::Control(Msg::Error { .. })) | Err(_)), "{r:?}");
    for (id, _) in &held {
        assert!(node.is_connected(&id.id));
    }
    // Oversized control frame from an unpaired peer: connection dropped, slot freed.
    let (id0, t0) = &mut held[0];
    proto::write_msg(t0, &Msg::Error { message: "x".repeat(100 * 1024) }).await.unwrap();
    let id0 = id0.id;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while node.is_connected(&id0) {
        assert!(std::time::Instant::now() < deadline, "oversized pre-pairing frame accepted");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (_, mut again) = open(addr).await;
    proto::write_msg(&mut again, &hello).await.unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), proto::read_frame(&mut again, &mut b, false)).await.unwrap().unwrap();
    assert!(matches!(r, Frame::Control(Msg::HelloAck { .. })));
}
