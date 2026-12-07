//! Sending side: block scheduling and the per-stream read/hash/send pipeline.
//!
//! All data streams of a transfer share one work queue. The queue is ordered file by
//! file, block by block, so concurrent streams write close to sequentially on the
//! receiver. That avoids zero-fill stalls on NTFS when blocks arrive at large offsets
//! out of order. Each stream runs a small pipeline: a blocking reader prepares the
//! next blocks (positional read and BLAKE3) while the async writer sends the current
//! one. A bounded channel provides backpressure, and buffers are recycled.

use std::collections::VecDeque;
use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::proto::{block_count, block_len, write_block, BlockHeader, EntryKind, PartialFile};
use crate::transfer::{Bitmap, SourceEntry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkItem {
    pub file: u32,
    pub block: u64,
}

/// Shared queue of blocks still to send.
#[derive(Default)]
pub struct WorkQueue {
    items: Mutex<VecDeque<WorkItem>>,
}

impl WorkQueue {
    /// Build the queue from the manifest and the receiver's `Accept`.
    pub fn build(sources: &[SourceEntry], block_size: u32, skip: &[u32], partial: &[PartialFile]) -> WorkQueue {
        let skip: std::collections::HashSet<u32> = skip.iter().copied().collect();
        let partial: std::collections::HashMap<u32, &Vec<(u64, u64)>> = partial.iter().map(|p| (p.file, &p.done)).collect();
        let mut q = VecDeque::new();
        for (i, s) in sources.iter().enumerate() {
            let i = i as u32;
            let EntryKind::File { size, .. } = s.entry.kind else { continue };
            if skip.contains(&i) || size == 0 {
                continue;
            }
            let n = block_count(size, block_size);
            let done = partial.get(&i).map(|r| Bitmap::from_ranges(n, r));
            for b in 0..n {
                if done.as_ref().is_some_and(|d| d.get(b)) {
                    continue;
                }
                q.push_back(WorkItem { file: i, block: b });
            }
        }
        WorkQueue { items: Mutex::new(q) }
    }
    pub fn pop(&self) -> Option<WorkItem> {
        self.items.lock().unwrap().pop_front()
    }
    pub fn len(&self) -> usize {
        self.items.lock().unwrap().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Bytes still queued.
    pub fn remaining_bytes(&self, sources: &[SourceEntry], block_size: u32) -> u64 {
        self.items.lock().unwrap().iter().map(|w| block_len(sources[w.file as usize].entry.size(), block_size, w.block) as u64).sum()
    }
}

/// State shared by all streams of one outgoing transfer.
pub struct SendShared {
    pub sources: Arc<Vec<SourceEntry>>,
    pub block_size: u32,
    pub queue: WorkQueue,
    pub sent_bytes: AtomicU64,
    /// `true` while paused (by either side).
    pub paused: watch::Receiver<bool>,
    pub cancel: CancellationToken,
    /// Files that failed to read on this side (index, error).
    pub read_errors: Mutex<Vec<(u32, String)>>,
    pub current: Mutex<String>,
}

struct Prepared {
    hdr: BlockHeader,
    buf: Vec<u8>,
}

/// Refuse to send from a file that differs from the one scanned into the manifest. Size
/// and modification time are compared, so a same-size in-place edit is caught too and a
/// resumed transfer never mixes old and new blocks.
fn check_unchanged(md: &std::fs::Metadata, size: u64, mtime_ns: Option<i64>) -> std::io::Result<()> {
    if md.len() != size {
        return Err(std::io::Error::other(format!("source changed since it was selected (size {} -> {})", size, md.len())));
    }
    if let Some(want) = mtime_ns {
        if md.modified().ok().and_then(crate::util::system_time_to_ns) != Some(want) {
            return Err(std::io::Error::other("source changed since it was selected (modification time differs)"));
        }
    }
    Ok(())
}

/// Blocking reader for one stream: pulls work items, reads and hashes them.
fn reader_loop(shared: Arc<SendShared>, tx: mpsc::Sender<Prepared>, mut free: std::sync::mpsc::Receiver<Vec<u8>>) {
    let bs = shared.block_size as usize;
    let mut cache: Option<(u32, File)> = None;
    let mut failed: std::collections::HashSet<u32> = Default::default();
    loop {
        if shared.cancel.is_cancelled() {
            return;
        }
        // Respect pause (poll; the async side wakes us via the watch value).
        while *shared.paused.borrow() {
            if shared.cancel.is_cancelled() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let Some(item) = shared.queue.pop() else { return };
        if failed.contains(&item.file) {
            continue;
        }
        let src = &shared.sources[item.file as usize];
        let EntryKind::File { size, mtime_ns, .. } = src.entry.kind else { continue };
        let len = block_len(size, shared.block_size, item.block) as usize;
        let mut buf = free.try_recv().unwrap_or_else(|_| Vec::with_capacity(bs));
        buf.resize(len, 0);
        let res: std::io::Result<()> = (|| {
            if cache.as_ref().map(|c| c.0) != Some(item.file) {
                let f = File::open(&src.local)?;
                check_unchanged(&f.metadata()?, size, mtime_ns)?;
                cache = Some((item.file, f));
                *shared.current.lock().unwrap() = src.entry.path.clone();
            }
            let f = &cache.as_ref().unwrap().1;
            crate::util::read_exact_at(f, &mut buf, item.block * shared.block_size as u64)
        })();
        if let Err(e) = res {
            tracing::warn!("read error on {}: {e}", src.local.display());
            failed.insert(item.file);
            shared.read_errors.lock().unwrap().push((item.file, e.to_string()));
            continue;
        }
        let hash = *blake3::hash(&buf).as_bytes();
        let p = Prepared { hdr: BlockHeader { file: item.file, block: item.block, len: len as u32, hash }, buf };
        if tx.blocking_send(p).is_err() {
            return;
        }
        // Keep `free` alive for buffer reuse.
        let _ = &mut free;
    }
}

/// Run one data stream until the queue is drained. Returns the number of blocks sent.
pub async fn run_stream<W: AsyncWrite + Unpin>(shared: Arc<SendShared>, w: &mut W) -> std::io::Result<u64> {
    let (tx, mut rx) = mpsc::channel::<Prepared>(3);
    let (free_tx, free_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let sh = shared.clone();
    let reader = tokio::task::spawn_blocking(move || reader_loop(sh, tx, free_rx));
    let mut n = 0u64;
    loop {
        let p = tokio::select! {
            _ = shared.cancel.cancelled() => break,
            p = rx.recv() => p,
        };
        let Some(p) = p else { break };
        write_block(w, &p.hdr, &p.buf).await.map_err(|e| match e {
            crate::proto::ProtoError::Io(io) => io,
            other => std::io::Error::other(other.to_string()),
        })?;
        shared.sent_bytes.fetch_add(p.hdr.len as u64, Ordering::Relaxed);
        n += 1;
        let _ = free_tx.send(p.buf);
    }
    w.flush().await?;
    drop(rx);
    let _ = reader.await;
    if shared.cancel.is_cancelled() {
        return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"));
    }
    Ok(n)
}

/// Persisted description of an outgoing transfer, so it can be resumed after restart.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OutgoingState {
    pub id: crate::proto::TransferId,
    pub peer: crate::identity::DeviceId,
    pub peer_name: String,
    pub sources: Vec<(crate::proto::Entry, PathBuf)>,
    pub block_size: u32,
    pub streams: u8,
    pub started_ms: u64,
    pub last_addr: Option<std::net::SocketAddr>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{read_frame, Entry, Frame};

    fn src(p: &str, local: PathBuf, size: u64) -> SourceEntry {
        SourceEntry { entry: Entry { path: p.into(), kind: EntryKind::File { size, mtime_ns: None, executable: false } }, local }
    }

    #[test]
    fn queue_respects_skip_and_partial() {
        let s = vec![
            src("a", "/a".into(), 65536 * 3),
            src("b", "/b".into(), 10),
            src("c", "/c".into(), 0),
            SourceEntry { entry: Entry { path: "d".into(), kind: EntryKind::Dir }, local: "/d".into() },
        ];
        let q = WorkQueue::build(&s, 65536, &[1], &[PartialFile { file: 0, done: vec![(1, 2)] }]);
        let mut items = vec![];
        while let Some(i) = q.pop() {
            items.push((i.file, i.block));
        }
        assert_eq!(items, vec![(0, 0), (0, 2)]);
    }

    #[tokio::test]
    async fn stream_sends_all_blocks_and_detects_change() {
        let d = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..200_000u32).map(|i| (i * 7) as u8).collect();
        std::fs::write(d.path().join("f"), &data).unwrap();
        std::fs::write(d.path().join("g"), b"short").unwrap();
        let sources = Arc::new(vec![src("f", d.path().join("f"), data.len() as u64), src("g", d.path().join("g"), 999)]);
        let (_ptx, prx) = watch::channel(false);
        let shared = Arc::new(SendShared {
            queue: WorkQueue::build(&sources, 65536, &[], &[]),
            sources: sources.clone(),
            block_size: 65536,
            sent_bytes: AtomicU64::new(0),
            paused: prx,
            cancel: CancellationToken::new(),
            read_errors: Mutex::new(vec![]),
            current: Mutex::new(String::new()),
        });
        let mut out = Vec::new();
        let n = run_stream(shared.clone(), &mut out).await.unwrap();
        assert_eq!(n, 4);
        assert_eq!(shared.sent_bytes.load(Ordering::Relaxed), data.len() as u64);
        let errs = shared.read_errors.lock().unwrap().clone();
        assert_eq!(errs.len(), 1, "g changed size");
        assert!(errs[0].1.contains("source changed"), "{errs:?}");
        // Decode and reassemble.
        let mut rd = &out[..];
        let mut buf = Vec::new();
        let mut re = vec![0u8; data.len()];
        while let Ok(Frame::Data(h)) = read_frame(&mut rd, &mut buf, true).await {
            assert_eq!(blake3::hash(&buf).as_bytes(), &h.hash);
            let off = h.block as usize * 65536;
            re[off..off + buf.len()].copy_from_slice(&buf);
        }
        assert_eq!(re, data);
    }

    #[tokio::test]
    async fn same_size_edit_is_detected_by_mtime() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f");
        std::fs::write(&p, b"0123456789").unwrap();
        let mtime = crate::util::system_time_to_ns(std::fs::metadata(&p).unwrap().modified().unwrap()).unwrap();
        let mk = |mtime_ns| {
            let sources = Arc::new(vec![SourceEntry {
                entry: Entry { path: "f".into(), kind: EntryKind::File { size: 10, mtime_ns: Some(mtime_ns), executable: false } },
                local: p.clone(),
            }]);
            let (_ptx, prx) = watch::channel(false);
            Arc::new(SendShared {
                queue: WorkQueue::build(&sources, 65536, &[], &[]),
                sources,
                block_size: 65536,
                sent_bytes: AtomicU64::new(0),
                paused: prx,
                cancel: CancellationToken::new(),
                read_errors: Mutex::new(vec![]),
                current: Mutex::new(String::new()),
            })
        };
        // Unchanged file: sent.
        let ok = mk(mtime);
        assert_eq!(run_stream(ok.clone(), &mut Vec::new()).await.unwrap(), 1);
        assert!(ok.read_errors.lock().unwrap().is_empty());
        // Same size, different modification time (edited in place): refused.
        let changed = mk(mtime - 5_000_000_000);
        assert_eq!(run_stream(changed.clone(), &mut Vec::new()).await.unwrap(), 0);
        let errs = changed.read_errors.lock().unwrap().clone();
        assert_eq!(errs.len(), 1);
        assert!(errs[0].1.contains("source changed"), "{errs:?}");
    }
}
