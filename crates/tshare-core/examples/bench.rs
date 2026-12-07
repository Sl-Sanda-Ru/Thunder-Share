//! Loopback throughput benchmark: runs a sender and a receiver node in one process,
//! pairs them, transfers generated data and reports throughput, CPU and memory.
//!
//! ```text
//! cargo run --release -p tshare-core --example bench -- --case 1g [--dir /fast/disk] [--streams 4] [--block-kib 4096]
//! cases: 1m 100m 1g 10g 100g small (5000 files, 4-64 KiB)
//! ```
//! Over loopback, the numbers measure the software stack (TLS, hashing, disk), not a
//! Thunderbolt link. CPU time is the sum for both nodes, because they share the process.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tshare_core::config::{NetworkMode, Paths, Settings};
use tshare_core::util::{fmt_bytes, fmt_rate};
use tshare_core::{Node, NodeEvent, NodeOptions, TransferState};

fn arg(name: &str) -> Option<String> {
    let a: Vec<String> = std::env::args().collect();
    a.iter().position(|x| x == name).and_then(|i| a.get(i + 1).cloned())
}

fn fill_file(path: &Path, size: u64, seed: u64) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::io::BufWriter::with_capacity(8 << 20, std::fs::File::create(path)?);
    let mut h = blake3::Hasher::new();
    h.update(&seed.to_le_bytes());
    let mut xof = h.finalize_xof();
    let mut buf = vec![0u8; 4 << 20];
    let mut left = size;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        xof.fill(&mut buf[..n]);
        f.write_all(&buf[..n])?;
        left -= n as u64;
    }
    f.flush()
}

#[cfg(target_os = "linux")]
fn cpu_secs() -> f64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let rest = s.rsplit(')').next().unwrap_or("");
    let f: Vec<&str> = rest.split_whitespace().collect();
    let tck = 100.0; // USER_HZ on Linux
    (f.get(11).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) + f.get(12).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0)) / tck
}
#[cfg(not(target_os = "linux"))]
fn cpu_secs() -> f64 {
    0.0
}

#[cfg(target_os = "linux")]
fn peak_rss_mib() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find(|l| l.starts_with("VmHWM:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<f64>().ok())
        })
        .map(|kb| kb / 1024.0)
        .unwrap_or(0.0)
}
#[cfg(not(target_os = "linux"))]
fn peak_rss_mib() -> f64 {
    0.0
}

fn hash_file(p: &Path) -> blake3::Hash {
    let mut h = blake3::Hasher::new();
    h.update_reader(std::fs::File::open(p).unwrap()).unwrap();
    h.finalize()
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let case = arg("--case").unwrap_or_else(|| "1g".into());
    let base = arg("--dir").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join(format!("tshare-bench-{}", std::process::id()));
    let streams: u8 = arg("--streams").and_then(|s| s.parse().ok()).unwrap_or(4);
    let block: u32 = arg("--block-kib").and_then(|s| s.parse().ok()).unwrap_or(4096) * 1024;
    let verify = std::env::args().any(|a| a == "--verify");
    let src = base.join("src");
    std::fs::create_dir_all(&src).unwrap();

    let t_gen = Instant::now();
    let (paths, total): (Vec<PathBuf>, u64) = match case.as_str() {
        "small" => {
            let d = src.join("many");
            std::fs::create_dir_all(&d).unwrap();
            let mut total = 0;
            for i in 0..5000u64 {
                let sz = 4096 + (i * 7919) % (60 * 1024);
                fill_file(&d.join(format!("f{i:05}.bin")), sz, i).unwrap();
                total += sz;
            }
            (vec![d], total)
        }
        c => {
            let size: u64 = match c {
                "1m" => 1 << 20,
                "100m" => 100 << 20,
                "1g" => 1 << 30,
                "10g" => 10 << 30,
                "100g" => 100 << 30,
                _ => panic!("unknown case {c}"),
            };
            let p = src.join(format!("data-{c}.bin"));
            fill_file(&p, size, 1).unwrap();
            (vec![p], size)
        }
    };
    eprintln!("generated {} in {:.1}s", fmt_bytes(total), t_gen.elapsed().as_secs_f64());

    let mk = |name: &str, home: PathBuf| {
        let s = Settings {
            device_name: name.into(),
            download_dir: home.join("dl"),
            network_mode: NetworkMode::AllInterfaces,
            auto_accept_trusted: true,
            streams,
            block_size: block,
            ..Default::default()
        };
        NodeOptions { paths: Paths::at(&home), listen: true, port: Some(0), discovery: false, settings: Some(s) }
    };
    let a = Node::start(mk("bench-a", base.join("a"))).await.unwrap();
    let b = Node::start(mk("bench-b", base.join("b"))).await.unwrap();
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    let addr = SocketAddr::from(([127, 0, 0, 1], b.listen_port().unwrap()));
    let id_b = a.pair_addr(addr).await.unwrap();
    let id_a = a.device_id();
    let mut prompts = 0;
    while prompts < 2 {
        tokio::select! {
            e = ea.recv() => if matches!(e, Ok(NodeEvent::PairingPrompt { .. })) { prompts += 1 },
            e = eb.recv() => if matches!(e, Ok(NodeEvent::PairingPrompt { .. })) { prompts += 1 },
        }
    }
    b.confirm_pairing(id_a, true).await;
    a.confirm_pairing(id_b, true).await;
    while !a.trusted_devices().iter().any(|t| t.id == id_b) || !b.trusted_devices().iter().any(|t| t.id == id_a) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let cpu0 = cpu_secs();
    let t0 = Instant::now();
    let id = a.send(id_b, paths.clone()).await.unwrap();
    let mut peak_rate: f64 = 0.0;
    loop {
        let ta = a.transfer(&id).unwrap();
        let tb = b.transfer(&id);
        peak_rate = peak_rate.max(ta.rate);
        if ta.state.is_finished() && tb.as_ref().is_some_and(|t| t.state.is_finished()) {
            assert_eq!(ta.state, TransferState::Completed, "{:?}", ta);
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let secs = t0.elapsed().as_secs_f64();
    let cpu = cpu_secs() - cpu0;
    if verify {
        if let [p] = paths.as_slice() {
            if p.is_file() {
                let d = base.join("b/dl").join(p.file_name().unwrap());
                assert_eq!(hash_file(p), hash_file(&d), "content mismatch");
                eprintln!("verified BLAKE3 of received file");
            }
        }
    }
    println!(
        "| {case} | {} | {streams} | {} KiB | {:.2} s | {} | {} | {:.0}% | {:.0} MiB |",
        fmt_bytes(total),
        block / 1024,
        secs,
        fmt_rate(total as f64 / secs),
        fmt_rate(peak_rate),
        cpu / secs * 100.0,
        peak_rss_mib()
    );
    a.shutdown();
    b.shutdown();
    if !std::env::args().any(|a| a == "--keep") {
        let _ = std::fs::remove_dir_all(&base);
    }
}
