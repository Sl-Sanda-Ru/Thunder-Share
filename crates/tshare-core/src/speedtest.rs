//! Link speed test: memory-to-memory throughput over the same TLS transport used for
//! transfers. No disk I/O is involved, so the result shows what the link and the
//! encryption can do. File transfers may still be slower if a disk is the bottleneck.
//!
//! Each test stream is a TLS connection whose `Hello` carries
//! `Role::SpeedTest { download, duration_ms, stream }`.
//! * **Upload** (`download = false`): the initiator sends data frames until its deadline
//!   and then `Bye`. The responder discards the payloads, answers `Ping`s with `Pong`s
//!   (used for latency), and finally replies `Pong { nonce: bytes_received }`.
//! * **Download** (`download = true`): the responder sends data frames for `duration_ms`
//!   and then `Bye`. The initiator counts the bytes.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;

use crate::proto::{read_frame, write_block, write_msg, BlockHeader, Frame, Msg, ProtoError};
use crate::tls::TlsStream;

/// Maximum test duration a responder accepts per direction.
pub const MAX_DURATION_MS: u32 = 30_000;
/// Payload size of each test frame.
pub const CHUNK: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeedPhase {
    Latency,
    Upload,
    Download,
    Done,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SpeedTestResult {
    /// Bytes/s from this computer to the peer.
    pub upload_bps: f64,
    /// Bytes/s from the peer to this computer.
    pub download_bps: f64,
    /// Lowest round-trip time seen on the data path, in milliseconds.
    pub latency_ms: f64,
    pub streams: u8,
    pub seconds: f64,
}

fn chunk() -> &'static [u8] {
    static BUF: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    BUF.get_or_init(|| {
        let mut v = vec![0u8; CHUNK];
        let mut x: u64 = 0x9e3779b97f4a7c15;
        for b in v.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x as u8;
        }
        v
    })
}

fn hdr() -> BlockHeader {
    BlockHeader { file: 0, block: 0, len: CHUNK as u32, hash: [0; 32] }
}

/// Responder side of one stream. Returns bytes moved.
pub async fn serve(mut tls: TlsStream, download: bool, duration_ms: u32) -> Result<u64, ProtoError> {
    let duration = Duration::from_millis(duration_ms.clamp(100, MAX_DURATION_MS) as u64);
    let hard_stop = Instant::now() + duration + Duration::from_secs(15);
    if download {
        let end = Instant::now() + duration;
        let mut sent = 0u64;
        while Instant::now() < end {
            write_block(&mut tls, &hdr(), chunk()).await?;
            sent += CHUNK as u64;
        }
        write_msg(&mut tls, &Msg::Bye).await?;
        let _ = tls.shutdown().await;
        return Ok(sent);
    }
    let mut buf = Vec::with_capacity(CHUNK);
    let mut received = 0u64;
    loop {
        let left = hard_stop.saturating_duration_since(Instant::now());
        let f = tokio::time::timeout(left, read_frame(&mut tls, &mut buf, true))
            .await
            .map_err(|_| ProtoError::Malformed("speed test ran too long"))??;
        match f {
            Frame::Data(h) => received += h.len as u64,
            Frame::Control(Msg::Ping { nonce }) => write_msg(&mut tls, &Msg::Pong { nonce }).await?,
            Frame::Control(Msg::Bye) => {
                write_msg(&mut tls, &Msg::Pong { nonce: received }).await?;
                let _ = tls.shutdown().await;
                return Ok(received);
            }
            Frame::Control(_) => return Err(ProtoError::Malformed("unexpected message in speed test")),
        }
    }
}

/// Measure the best of `n` ping round trips on a fresh upload stream (before sending data).
pub async fn latency(tls: &mut TlsStream, n: u32) -> Result<f64, ProtoError> {
    let mut best = f64::MAX;
    let mut buf = Vec::new();
    for i in 0..n {
        let t = Instant::now();
        write_msg(tls, &Msg::Ping { nonce: i as u64 }).await?;
        loop {
            match tokio::time::timeout(Duration::from_secs(5), read_frame(tls, &mut buf, false))
                .await
                .map_err(|_| ProtoError::Malformed("ping timeout"))??
            {
                Frame::Control(Msg::Pong { nonce }) if nonce == i as u64 => break,
                Frame::Control(_) => continue,
                Frame::Data(_) => return Err(ProtoError::Malformed("unexpected data")),
            }
        }
        best = best.min(t.elapsed().as_secs_f64() * 1000.0);
    }
    Ok(best)
}

/// Initiator side of an upload stream: send until `end`, then collect the peer's byte count.
pub async fn upload(mut tls: TlsStream, end: Instant, sent: Arc<AtomicU64>) -> Result<u64, ProtoError> {
    while Instant::now() < end {
        write_block(&mut tls, &hdr(), chunk()).await?;
        sent.fetch_add(CHUNK as u64, Ordering::Relaxed);
    }
    write_msg(&mut tls, &Msg::Bye).await?;
    let mut buf = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(15), read_frame(&mut tls, &mut buf, false))
            .await
            .map_err(|_| ProtoError::Malformed("no result from peer"))??
        {
            Frame::Control(Msg::Pong { nonce }) => return Ok(nonce),
            Frame::Control(_) => continue,
            Frame::Data(_) => return Err(ProtoError::Malformed("unexpected data")),
        }
    }
}

/// Initiator side of a download stream: count bytes until the peer says `Bye`.
pub async fn download(mut tls: TlsStream, got: Arc<AtomicU64>, limit: Duration) -> Result<u64, ProtoError> {
    let mut buf = Vec::with_capacity(CHUNK);
    let mut total = 0u64;
    let deadline = Instant::now() + limit;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, read_frame(&mut tls, &mut buf, true))
            .await
            .map_err(|_| ProtoError::Malformed("download timed out"))??
        {
            Frame::Data(h) => {
                total += h.len as u64;
                got.fetch_add(h.len as u64, Ordering::Relaxed);
            }
            Frame::Control(Msg::Bye) => return Ok(total),
            Frame::Control(_) => continue,
        }
    }
}
