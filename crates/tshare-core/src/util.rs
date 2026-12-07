//! Small helpers: time, formatting, rate estimation, positional file I/O.

use std::fs::File;
use std::io;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static FILE_OWNER: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();

/// If the app ever runs as root on behalf of a normal user, set that user's
/// uid/gid here so received files and config end up owned by the user, not root.
pub fn set_file_owner(uid: u32, gid: u32) {
    let _ = FILE_OWNER.set((uid, gid));
}

/// Give `p` to the configured owner (no-op unless [`set_file_owner`] was called).
pub fn fix_owner(p: &std::path::Path) {
    #[cfg(unix)]
    if let Some((u, g)) = FILE_OWNER.get() {
        if let Err(e) = std::os::unix::fs::lchown(p, Some(*u), Some(*g)) {
            tracing::debug!("chown {}: {e}", p.display());
        }
    }
    #[cfg(not(unix))]
    let _ = p;
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

pub fn system_time_to_ns(t: SystemTime) -> Option<i64> {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_nanos()).ok(),
        Err(e) => i64::try_from(e.duration().as_nanos()).ok().map(|v| -v),
    }
}

pub fn ns_to_system_time(ns: i64) -> SystemTime {
    if ns >= 0 {
        UNIX_EPOCH + Duration::from_nanos(ns as u64)
    } else {
        UNIX_EPOCH - Duration::from_nanos(ns.unsigned_abs())
    }
}

/// Human readable byte count (binary units).
pub fn fmt_bytes(n: u64) -> String {
    const U: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.2} {}", U[i])
    }
}

/// Human readable rate in bytes/s, also shown as Gbit/s for fast links.
pub fn fmt_rate(bps: f64) -> String {
    if bps >= 125_000_000.0 {
        format!("{}/s ({:.2} Gbit/s)", fmt_bytes(bps as u64), bps * 8.0 / 1e9)
    } else {
        format!("{}/s", fmt_bytes(bps as u64))
    }
}

pub fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}h {:02}m {:02}s", s / 3600, (s % 3600) / 60, s % 60)
    } else if s >= 60 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

/// Exponentially weighted throughput estimator sampled at most every 250 ms.
#[derive(Debug, Clone)]
pub struct RateMeter {
    last_t: Instant,
    last_bytes: u64,
    rate: f64,
    primed: bool,
}

impl Default for RateMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl RateMeter {
    pub fn new() -> Self {
        RateMeter { last_t: Instant::now(), last_bytes: 0, rate: 0.0, primed: false }
    }
    /// Feed the cumulative byte counter; returns the smoothed rate (bytes/s).
    pub fn update(&mut self, total_bytes: u64) -> f64 {
        let now = Instant::now();
        let dt = now.duration_since(self.last_t).as_secs_f64();
        if dt >= 0.25 {
            let inst = total_bytes.saturating_sub(self.last_bytes) as f64 / dt;
            self.rate = if self.primed { 0.7 * self.rate + 0.3 * inst } else { inst };
            self.primed = true;
            self.last_t = now;
            self.last_bytes = total_bytes;
        }
        self.rate
    }
    pub fn reset_baseline(&mut self, total_bytes: u64) {
        self.last_t = Instant::now();
        self.last_bytes = total_bytes;
        self.rate = 0.0;
        self.primed = false;
    }
    pub fn rate(&self) -> f64 {
        self.rate
    }
}

pub fn eta(remaining: u64, rate: f64) -> Option<Duration> {
    if rate > 1.0 {
        Some(Duration::from_secs_f64(remaining as f64 / rate))
    } else {
        None
    }
}

/// Read exactly `buf.len()` bytes at `offset` without moving a shared cursor.
pub fn read_exact_at(f: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(f, buf, offset)?;
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(f, buf, offset)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "file shrank while reading"));
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}

/// Write all of `buf` at `offset`.
pub fn write_all_at(f: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::write_at(f, buf, offset)?;
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_write(f, buf, offset)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "write returned 0"));
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

/// Write-behind for received data (Linux).
///
/// Without it, received blocks pile up in the page cache as dirty pages until the kernel's
/// global dirty limit (several GB on a desktop) is reached; then every writer is blocked
/// until the backlog drains at disk speed. On a disk slower than the link (QLC SSD, USB
/// drive) the transfer runs in bursts with multi-second stalls at a few KB/s.
///
/// Each data-stream writer thread instead starts writeback for every block right after
/// writing it, and once more than [`WRITE_BEHIND_LIMIT`] of its own data is in flight it
/// waits for the oldest range to reach the disk and drops it from the page cache. The
/// transfer then runs steadily at disk speed, and received files do not evict the
/// user's working set from the cache. `TSHARE_WRITE_BEHIND=0` turns it off.
#[cfg(target_os = "linux")]
pub mod write_behind {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::fs::File;
    use std::os::fd::AsRawFd;
    use std::sync::Arc;

    /// Unwritten bytes one writer thread may have in flight. With the default 4 streams up
    /// to 1 GiB waits in the page cache: small transfers still finish at link speed, while
    /// large ones stay well below the kernel's global dirty limit (default 20% of
    /// available memory), whose blocking is what causes the long stalls.
    pub const WRITE_BEHIND_LIMIT: u64 = 256 << 20;

    /// Ranges whose writeback was started but not yet waited for, and their total size.
    type Queue = (VecDeque<(Arc<File>, u64, u64)>, u64);

    thread_local! {
        static QUEUE: RefCell<Queue> = const { RefCell::new((VecDeque::new(), 0)) };
    }

    /// Call after writing `len` bytes at `offset` of `f` on a data-stream writer thread.
    pub fn after_write(f: &Arc<File>, offset: u64, len: u64) {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ENABLED.get_or_init(|| std::env::var("TSHARE_WRITE_BEHIND").map_or(true, |v| v != "0")) {
            return;
        }
        // Errors are ignored: this only shapes I/O timing; durability is handled by the
        // explicit sync before each checkpoint and on finalise.
        unsafe {
            libc::sync_file_range(f.as_raw_fd(), offset as i64, len as i64, libc::SYNC_FILE_RANGE_WRITE);
        }
        QUEUE.with(|q| {
            let (q, pending) = &mut *q.borrow_mut();
            q.push_back((f.clone(), offset, len));
            *pending += len;
            while *pending > WRITE_BEHIND_LIMIT {
                let Some((f, o, l)) = q.pop_front() else { break };
                *pending -= l;
                let fd = f.as_raw_fd();
                unsafe {
                    libc::sync_file_range(
                        fd,
                        o as i64,
                        l as i64,
                        libc::SYNC_FILE_RANGE_WAIT_BEFORE | libc::SYNC_FILE_RANGE_WRITE | libc::SYNC_FILE_RANGE_WAIT_AFTER,
                    );
                    libc::posix_fadvise(fd, o as i64, l as i64, libc::POSIX_FADV_DONTNEED);
                }
            }
        });
    }

    /// Release the files held by this thread's queue (call when the stream ends).
    pub fn clear() {
        QUEUE.with(|q| {
            let (q, pending) = &mut *q.borrow_mut();
            q.clear();
            *pending = 0;
        });
    }
}

/// Write `data` to `path` atomically (temp file + rename) with restrictive permissions.
pub fn atomic_write(path: &std::path::Path, data: &[u8], private: bool) -> io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp{}", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let _ = private;
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    fix_owner(dir);
    fix_owner(path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formatting() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(1536), "1.50 KiB");
        assert!(fmt_rate(2.5e9).contains("Gbit/s"));
        assert_eq!(fmt_duration(Duration::from_secs(3725)), "1h 02m 05s");
    }
    #[test]
    fn time_roundtrip() {
        let t = SystemTime::now();
        let ns = system_time_to_ns(t).unwrap();
        assert_eq!(system_time_to_ns(ns_to_system_time(ns)).unwrap(), ns);
        assert_eq!(ns_to_system_time(-5), UNIX_EPOCH - Duration::from_nanos(5));
    }
    #[test]
    fn positional_io() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f");
        let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&p).unwrap();
        write_all_at(&f, b"world", 6).unwrap();
        write_all_at(&f, b"hello ", 0).unwrap();
        let mut b = [0u8; 11];
        read_exact_at(&f, &mut b, 0).unwrap();
        assert_eq!(&b, b"hello world");
        let mut big = [0u8; 20];
        assert!(read_exact_at(&f, &mut big, 0).is_err());
    }
}
