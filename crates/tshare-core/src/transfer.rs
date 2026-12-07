//! Types shared by the sending and receiving sides: transfer status, block bitmaps,
//! manifest construction and validation.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::identity::DeviceId;
use crate::proto::{block_count, Entry, EntryKind, TransferId, MAX_ENTRIES};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferState {
    /// Outgoing: offer sent, waiting for the receiver.
    Offered,
    /// Incoming: waiting for the local user to accept or reject.
    AwaitingApproval,
    Active,
    Paused {
        local: bool,
        remote: bool,
    },
    /// Connection lost; resumable.
    Interrupted,
    Completed,
    Cancelled,
    Rejected(String),
    Failed(String),
}

impl TransferState {
    pub fn is_finished(&self) -> bool {
        matches!(self, TransferState::Completed | TransferState::Cancelled | TransferState::Rejected(_) | TransferState::Failed(_))
    }
    pub fn label(&self) -> String {
        match self {
            TransferState::Offered => "Waiting for receiver".into(),
            TransferState::AwaitingApproval => "Awaiting approval".into(),
            TransferState::Active => "Transferring".into(),
            TransferState::Paused { local: true, .. } => "Paused".into(),
            TransferState::Paused { .. } => "Paused by peer".into(),
            TransferState::Interrupted => "Interrupted (will resume)".into(),
            TransferState::Completed => "Completed".into(),
            TransferState::Cancelled => "Cancelled".into(),
            TransferState::Rejected(r) => format!("Rejected: {r}"),
            TransferState::Failed(e) => format!("Failed: {e}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    Outgoing,
    Incoming,
}

/// Snapshot of a transfer for UIs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransferInfo {
    pub id: TransferId,
    pub direction: Direction,
    pub peer: DeviceId,
    pub peer_name: String,
    pub state: TransferState,
    pub total_files: u32,
    pub done_files: u32,
    pub failed_files: u32,
    pub total_bytes: u64,
    pub done_bytes: u64,
    /// Bytes/s, smoothed.
    pub rate: f64,
    pub eta_secs: Option<u64>,
    pub started_ms: u64,
    pub current: String,
    /// Up to 20 top-level names for display.
    pub preview: Vec<String>,
    /// Destination folder (incoming) or source root (outgoing).
    pub location: String,
    pub errors: Vec<String>,
}

/// Fixed-size bitmap of received blocks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Bitmap {
    bits: Vec<u64>,
    len: u64,
    ones: u64,
}

impl Bitmap {
    pub fn new(len: u64) -> Bitmap {
        Bitmap { bits: vec![0; len.div_ceil(64) as usize], len, ones: 0 }
    }
    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn count(&self) -> u64 {
        self.ones
    }
    pub fn is_full(&self) -> bool {
        self.ones == self.len
    }
    pub fn get(&self, i: u64) -> bool {
        i < self.len && self.bits[(i / 64) as usize] & (1 << (i % 64)) != 0
    }
    /// Set bit `i`; returns true if it was newly set.
    pub fn set(&mut self, i: u64) -> bool {
        if i >= self.len {
            return false;
        }
        let w = &mut self.bits[(i / 64) as usize];
        let m = 1u64 << (i % 64);
        if *w & m == 0 {
            *w |= m;
            self.ones += 1;
            true
        } else {
            false
        }
    }
    /// Encode set bits as half-open ranges.
    pub fn to_ranges(&self) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.len {
            if self.get(i) {
                let s = i;
                while i < self.len && self.get(i) {
                    i += 1;
                }
                out.push((s, i));
            } else {
                // Skip whole zero words quickly.
                if i % 64 == 0 && self.bits[(i / 64) as usize] == 0 {
                    i += 64;
                } else {
                    i += 1;
                }
            }
        }
        out
    }
    /// Build from ranges; out-of-range or inverted ranges are clipped/ignored.
    pub fn from_ranges(len: u64, ranges: &[(u64, u64)]) -> Bitmap {
        let mut b = Bitmap::new(len);
        for &(s, e) in ranges {
            let e = e.min(len);
            let mut i = s;
            while i < e {
                b.set(i);
                i += 1;
            }
        }
        b
    }
}

/// One manifest entry plus where it lives on the sending machine.
#[derive(Debug, Clone)]
pub struct SourceEntry {
    pub entry: Entry,
    pub local: PathBuf,
}

#[derive(Debug, Default, Clone)]
pub struct ScanReport {
    pub skipped_symlinks: Vec<PathBuf>,
    pub skipped_special: Vec<PathBuf>,
    pub errors: Vec<String>,
}

fn is_hidden(name: &str, md: &std::fs::Metadata) -> bool {
    let _ = md;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if md.file_attributes() & 0x2 != 0 {
            return true;
        }
    }
    name.starts_with('.')
}

fn file_entry(rel: String, md: &std::fs::Metadata) -> Entry {
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        md.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = false;
    Entry {
        path: rel,
        kind: EntryKind::File { size: md.len(), mtime_ns: md.modified().ok().and_then(crate::util::system_time_to_ns), executable },
    }
}

/// Build a manifest from user-selected files and folders. Symbolic links are never
/// followed. They, and special files, are reported and skipped.
pub fn scan_sources(paths: &[PathBuf], include_hidden: bool) -> std::io::Result<(Vec<SourceEntry>, ScanReport)> {
    let mut out = Vec::new();
    let mut rep = ScanReport::default();
    let mut top_names = HashSet::new();
    for p in paths {
        let md = std::fs::symlink_metadata(p)?;
        let name = p
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{} has no file name", p.display())))?;
        if !top_names.insert(name.clone()) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("two selected items are both named {name:?}")));
        }
        if md.file_type().is_symlink() {
            rep.skipped_symlinks.push(p.clone());
            continue;
        }
        if md.is_file() {
            out.push(SourceEntry { entry: file_entry(name, &md), local: p.clone() });
        } else if md.is_dir() {
            out.push(SourceEntry { entry: Entry { path: name.clone(), kind: EntryKind::Dir }, local: p.clone() });
            walk(p, &name, include_hidden, &mut out, &mut rep);
        } else {
            rep.skipped_special.push(p.clone());
        }
        if out.len() > MAX_ENTRIES as usize {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "too many files (limit 1,000,000)"));
        }
    }
    Ok((out, rep))
}

fn walk(dir: &Path, rel: &str, include_hidden: bool, out: &mut Vec<SourceEntry>, rep: &mut ScanReport) {
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => {
            rep.errors.push(format!("{}: {e}", dir.display()));
            return;
        }
    };
    let mut children: Vec<_> = rd.flatten().collect();
    children.sort_by_key(|e| e.file_name());
    for c in children {
        if out.len() > MAX_ENTRIES as usize {
            return;
        }
        let p = c.path();
        let md = match std::fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) => {
                rep.errors.push(format!("{}: {e}", p.display()));
                continue;
            }
        };
        let name = c.file_name().to_string_lossy().into_owned();
        if !include_hidden && is_hidden(&name, &md) {
            continue;
        }
        let r = format!("{rel}/{name}");
        if md.file_type().is_symlink() {
            rep.skipped_symlinks.push(p);
        } else if md.is_dir() {
            out.push(SourceEntry { entry: Entry { path: r.clone(), kind: EntryKind::Dir }, local: p.clone() });
            walk(&p, &r, include_hidden, out, rep);
        } else if md.is_file() {
            out.push(SourceEntry { entry: file_entry(r, &md), local: p });
        } else {
            rep.skipped_special.push(p);
        }
    }
}

/// Stable hash of a manifest, used to match a resumed transfer with saved partial state.
pub fn manifest_hash(entries: &[Entry], block_size: u32) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key("thunder-share manifest v1");
    h.update(&block_size.to_le_bytes());
    for e in entries {
        h.update(&postcard::to_stdvec(e).expect("entry encode"));
    }
    *h.finalize().as_bytes()
}

/// Validate a manifest received from a peer. Returns sanitised local components per entry.
pub fn validate_manifest(entries: &[Entry], total_bytes: u64) -> Result<Vec<Vec<String>>, String> {
    let mut comps = Vec::with_capacity(entries.len());
    let mut seen = HashSet::with_capacity(entries.len());
    let mut files = HashSet::new();
    let mut sum: u64 = 0;
    for e in entries {
        let c = crate::pathsafe::validate_remote_path(&e.path).map_err(|err| format!("{:?}: {err}", e.path))?;
        let key = c.join("/");
        let key_ci = if cfg!(windows) { key.to_lowercase() } else { key.clone() };
        if !seen.insert(key_ci.clone()) {
            return Err(format!("duplicate entry {:?}", e.path));
        }
        if let EntryKind::File { size, .. } = e.kind {
            sum = sum.checked_add(size).ok_or("size overflow")?;
            files.insert(key_ci);
        }
        comps.push(c);
    }
    // A file may not also be used as a directory prefix of another entry.
    for c in &comps {
        let mut prefix = String::new();
        for part in &c[..c.len().saturating_sub(1)] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            let k = if cfg!(windows) { prefix.to_lowercase() } else { prefix.clone() };
            if files.contains(&k) {
                return Err(format!("{prefix:?} is both a file and a folder"));
            }
        }
    }
    if sum != total_bytes {
        return Err("total size does not match file list".into());
    }
    Ok(comps)
}

/// Number of blocks of each entry (0 for directories).
pub fn blocks_of(e: &Entry, block_size: u32) -> u64 {
    match e.kind {
        EntryKind::File { size, .. } => block_count(size, block_size),
        EntryKind::Dir => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmap_ranges() {
        let mut b = Bitmap::new(200);
        for i in [0, 1, 2, 63, 64, 65, 130, 199] {
            assert!(b.set(i));
        }
        assert!(!b.set(1));
        assert!(!b.set(500));
        assert_eq!(b.count(), 8);
        let r = b.to_ranges();
        assert_eq!(r, vec![(0, 3), (63, 66), (130, 131), (199, 200)]);
        assert_eq!(Bitmap::from_ranges(200, &r), b);
        // Hostile ranges are clipped.
        let c = Bitmap::from_ranges(10, &[(5, 1000), (9, 2)]);
        assert_eq!(c.count(), 5);
        let mut f = Bitmap::new(3);
        (0..3).for_each(|i| {
            f.set(i);
        });
        assert!(f.is_full());
        assert!(Bitmap::new(0).is_full());
    }

    #[test]
    fn scan_and_validate() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("folder");
        std::fs::create_dir_all(root.join("sub/empty")).unwrap();
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::write(root.join("sub/b.bin"), vec![1u8; 1000]).unwrap();
        std::fs::write(root.join(".hidden"), b"h").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", root.join("link")).unwrap();
        let single = d.path().join("single.dat");
        std::fs::write(&single, b"x").unwrap();
        let (entries, rep) = scan_sources(&[root.clone(), single.clone()], true).unwrap();
        let paths: Vec<_> = entries.iter().map(|e| e.entry.path.as_str()).collect();
        assert!(paths.contains(&"folder/sub/b.bin"));
        assert!(paths.contains(&"folder/sub/empty"));
        assert!(paths.contains(&"folder/.hidden"));
        assert!(paths.contains(&"single.dat"));
        #[cfg(unix)]
        assert_eq!(rep.skipped_symlinks.len(), 1);
        let _ = rep;
        let (nohidden, _) = scan_sources(std::slice::from_ref(&root), false).unwrap();
        assert!(!nohidden.iter().any(|e| e.entry.path.ends_with(".hidden")));
        let list: Vec<Entry> = entries.iter().map(|e| e.entry.clone()).collect();
        let total: u64 = list.iter().map(|e| e.size()).sum();
        assert_eq!(total, 5 + 1000 + 1 + 1);
        assert!(validate_manifest(&list, total).is_ok());
        assert!(validate_manifest(&list, total + 1).is_err());
        // Duplicate names in the selection are refused.
        assert!(scan_sources(&[single.clone(), single], true).is_err());
    }

    #[test]
    fn manifest_rejections() {
        let f = |p: &str, s: u64| Entry { path: p.into(), kind: EntryKind::File { size: s, mtime_ns: None, executable: false } };
        assert!(validate_manifest(&[f("../x", 1)], 1).is_err());
        assert!(validate_manifest(&[f("a", 1), f("a", 1)], 2).is_err());
        assert!(validate_manifest(&[f("a", 1), f("a/b", 1)], 2).is_err());
        assert!(validate_manifest(&[f("a", u64::MAX), f("b", 2)], 1).is_err());
        assert!(validate_manifest(&[f("a/b", 1), f("a/c", 1)], 2).is_ok());
    }

    #[test]
    fn manifest_hash_stable() {
        let e = vec![Entry { path: "a".into(), kind: EntryKind::Dir }];
        assert_eq!(manifest_hash(&e, 4096), manifest_hash(&e.clone(), 4096));
        assert_ne!(manifest_hash(&e, 4096), manifest_hash(&e, 8192));
    }
}
