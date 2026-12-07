//! Receiving side of a transfer: block placement, verification, resumable state and
//! final placement of files under the download folder.
//!
//! Layout while a transfer is in progress:
//!
//! ```text
//! <download_dir>/.tshare-partial/<transfer-id>/state.json   resumable state
//! <download_dir>/.tshare-partial/<transfer-id>/<n>.part     data of entry n
//! ```
//!
//! A `.part` file is moved to its final name only after all of its blocks have been
//! received and hash-verified. Files therefore never show up half-written.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::value::RawValue;

use crate::identity::DeviceId;
use crate::pathsafe::{place_under, unique_name, ConflictPolicy};
use crate::proto::{block_count, block_len, BlockHeader, Entry, EntryKind, PartialFile, TransferId};
use crate::transfer::{manifest_hash, Bitmap};

pub const PARTIAL_DIR: &str = ".tshare-partial";

#[derive(Debug)]
pub struct IncomingFile {
    pub nblocks: u64,
    pub done: Bitmap,
    pub finished: bool,
    pub failed: Option<String>,
    handle: Option<Arc<File>>,
    /// Block hashes seen in this session (only kept when verify-after-write is on).
    hashes: Option<Vec<Option<[u8; 32]>>>,
    /// Blocks were written since the `.part` data was last synced to disk.
    unsynced: bool,
}

impl IncomingFile {
    fn new(nblocks: u64, done: Bitmap, verify: bool) -> IncomingFile {
        IncomingFile {
            nblocks,
            done,
            finished: false,
            failed: None,
            handle: None,
            hashes: verify.then(|| vec![None; nblocks as usize]),
            unsynced: false,
        }
    }
}

/// Saved form of an [`Incoming`] (written to `state.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncomingState {
    pub id: TransferId,
    pub peer: DeviceId,
    pub peer_name: String,
    pub entries: Vec<Entry>,
    pub block_size: u32,
    pub dest_root: PathBuf,
    pub top_map: HashMap<String, String>,
    pub done: Vec<(u32, Vec<(u64, u64)>)>,
    pub finished: Vec<u32>,
    pub failed: Vec<(u32, String)>,
    pub manifest_hash: [u8; 32],
    pub started_ms: u64,
}

/// Pointer stored in the app data dir so interrupted transfers are found after restart.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncomingIndex {
    pub state_file: PathBuf,
}

pub struct Incoming {
    pub id: TransferId,
    pub peer: DeviceId,
    pub peer_name: String,
    pub entries: Vec<Entry>,
    pub comps: Vec<Vec<String>>,
    pub block_size: u32,
    pub dest_root: PathBuf,
    pub partial_dir: PathBuf,
    pub top_map: HashMap<String, String>,
    pub files: Vec<IncomingFile>,
    pub total_bytes: u64,
    pub bytes_done: u64,
    pub policy: ConflictPolicy,
    pub verify_after_write: bool,
    pub fsync: bool,
    pub manifest_hash: [u8; 32],
    pub started_ms: u64,
    pub errors: Vec<String>,
    pub index_file: PathBuf,
    pub last_file: String,
    dirty: bool,
    last_save: Instant,
    /// Set by `cleanup`; no state may be written afterwards.
    cleaned: bool,
    /// The manifest serialised once, reused by every state save.
    manifest_json: Arc<RawValue>,
    /// Orders state writes that happen outside the lock (see [`StateSnapshot`]).
    saves: Arc<Mutex<SaveCursor>>,
    save_seq: u64,
}

#[derive(Debug, Default)]
struct SaveCursor {
    written: u64,
    cleaned: bool,
}

/// Point-in-time copy of the resumable state, taken under the [`Incoming`] lock (cheap:
/// block bitmaps only) and written by [`StateSnapshot::write`] without it.
pub struct StateSnapshot {
    seq: u64,
    saves: Arc<Mutex<SaveCursor>>,
    path: PathBuf,
    id: TransferId,
    peer: DeviceId,
    peer_name: String,
    manifest: Arc<RawValue>,
    block_size: u32,
    dest_root: PathBuf,
    top_map: HashMap<String, String>,
    partial: Vec<(u32, Bitmap)>,
    finished: Vec<u32>,
    failed: Vec<(u32, String)>,
    manifest_hash: [u8; 32],
    started_ms: u64,
    /// `.part` files with blocks recorded in this snapshot that may not be on disk yet:
    /// the open handle if there is one, else the path.
    sync: Vec<(Option<Arc<File>>, PathBuf)>,
}

/// Same layout as [`IncomingState`], with the manifest spliced in pre-serialised.
#[derive(Serialize)]
struct StateOut<'a> {
    id: &'a TransferId,
    peer: &'a DeviceId,
    peer_name: &'a str,
    entries: &'a RawValue,
    block_size: u32,
    dest_root: &'a Path,
    top_map: &'a HashMap<String, String>,
    done: Vec<(u32, Vec<(u64, u64)>)>,
    finished: &'a [u32],
    failed: &'a [(u32, String)],
    manifest_hash: &'a [u8; 32],
    started_ms: u64,
}

impl StateSnapshot {
    /// Make the recorded blocks durable (`sync_data` on the `.part` files), then write
    /// `state.json` atomically. A snapshot older than one already written, or taken
    /// before `cleanup`, is dropped.
    pub fn write(self) -> std::io::Result<()> {
        for (h, p) in &self.sync {
            let r = match h {
                Some(f) => f.sync_data(),
                None => match OpenOptions::new().write(true).open(p) {
                    Ok(f) => f.sync_data(),
                    // Finalised (moved away) or removed meanwhile: nothing to protect.
                    Err(_) => Ok(()),
                },
            };
            r?;
        }
        let out = StateOut {
            id: &self.id,
            peer: &self.peer,
            peer_name: &self.peer_name,
            entries: &self.manifest,
            block_size: self.block_size,
            dest_root: &self.dest_root,
            top_map: &self.top_map,
            done: self.partial.iter().map(|(i, b)| (*i, b.to_ranges())).collect(),
            finished: &self.finished,
            failed: &self.failed,
            manifest_hash: &self.manifest_hash,
            started_ms: self.started_ms,
        };
        let b = serde_json::to_vec(&out).map_err(std::io::Error::other)?;
        let mut cur = self.saves.lock().unwrap();
        if cur.cleaned || cur.written >= self.seq {
            return Ok(());
        }
        crate::util::atomic_write(&self.path, &b, false)?;
        cur.written = self.seq;
        Ok(())
    }
}

/// Work of finalising one file that runs without the [`Incoming`] lock: optional
/// re-read verification, fsync, timestamps and the rename into place.
pub struct FinalizeJob {
    file: u32,
    handle: Arc<File>,
    part: PathBuf,
    size: u64,
    mtime_ns: Option<i64>,
    executable: bool,
    block_size: u32,
    hashes: Option<Vec<Option<[u8; 32]>>>,
    fsync: bool,
    dest_root: PathBuf,
    comps: Vec<String>,
    policy: ConflictPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FinalizeError {
    /// Re-read data did not match the block hashes; the file's blocks are requested again.
    #[error("verification failed at block {0}")]
    Verify(u64),
    #[error("{0}")]
    Other(String),
}

impl FinalizeJob {
    pub fn file(&self) -> u32 {
        self.file
    }

    pub fn run(self) -> Result<Option<PathBuf>, FinalizeError> {
        let o = |e: std::io::Error| FinalizeError::Other(e.to_string());
        if let Some(hs) = &self.hashes {
            let mut buf = vec![0u8; self.block_size as usize];
            for (b, hh) in hs.iter().enumerate() {
                let Some(expect) = hh else { continue };
                let len = block_len(self.size, self.block_size, b as u64) as usize;
                crate::util::read_exact_at(&self.handle, &mut buf[..len], b as u64 * self.block_size as u64).map_err(o)?;
                if blake3::hash(&buf[..len]).as_bytes() != expect {
                    return Err(FinalizeError::Verify(b as u64));
                }
            }
        }
        if self.fsync {
            self.handle.sync_all().map_err(o)?;
        }
        if let Some(ns) = self.mtime_ns {
            let _ = self.handle.set_modified(crate::util::ns_to_system_time(ns));
        }
        #[cfg(unix)]
        if self.executable {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(m) = self.handle.metadata() {
                let mut p = m.permissions();
                p.set_mode(p.mode() | ((p.mode() & 0o444) >> 2));
                let _ = self.handle.set_permissions(p);
            }
        }
        let _ = self.executable;
        drop(self.handle);
        let mut dest = place_under(&self.dest_root, &self.comps, true).map_err(|e| FinalizeError::Other(e.to_string()))?;
        let mut skipped = false;
        if let Ok(md) = std::fs::symlink_metadata(&dest) {
            match self.policy {
                ConflictPolicy::Rename => dest = unique_name(&dest),
                ConflictPolicy::Overwrite => {
                    if md.is_dir() || md.file_type().is_symlink() {
                        dest = unique_name(&dest);
                    }
                }
                ConflictPolicy::Skip => skipped = true,
            }
        }
        if skipped {
            let _ = std::fs::remove_file(&self.part);
            return Ok(None);
        }
        std::fs::rename(&self.part, &dest).map_err(|e| FinalizeError::Other(format!("cannot move into place: {e}")))?;
        crate::util::fix_owner(&dest);
        Ok(Some(dest))
    }
}

fn manifest_raw(entries: &[Entry]) -> Arc<RawValue> {
    let s = serde_json::to_string(entries).expect("manifest serialize");
    Arc::from(RawValue::from_string(s).expect("valid JSON"))
}

#[derive(Debug, thiserror::Error)]
pub enum BlockError {
    #[error("protocol violation: {0}")]
    Protocol(&'static str),
    #[error("block hash mismatch (file {0}, block {1})")]
    Hash(u32, u64),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

/// Result of storing a block.
#[derive(Debug, PartialEq, Eq)]
pub enum BlockOutcome {
    Stored,
    Duplicate,
    /// File is complete and must be finalised.
    FileComplete(u32),
}

impl Incoming {
    /// Create state for a newly accepted transfer. `comps` comes from `validate_manifest`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: TransferId,
        peer: DeviceId,
        peer_name: String,
        entries: Vec<Entry>,
        comps: Vec<Vec<String>>,
        block_size: u32,
        dest_root: PathBuf,
        policy: ConflictPolicy,
        verify_after_write: bool,
        fsync: bool,
        index_dir: &Path,
    ) -> std::io::Result<Incoming> {
        let existed = dest_root.exists();
        std::fs::create_dir_all(&dest_root)?;
        if !existed {
            crate::util::fix_owner(&dest_root);
        }
        let partial_dir = dest_root.join(PARTIAL_DIR).join(id.to_hex());
        std::fs::create_dir_all(&partial_dir)?;
        crate::util::fix_owner(&dest_root.join(PARTIAL_DIR));
        crate::util::fix_owner(&partial_dir);
        // Resolve top-level name clashes once, up front, so a resumed transfer keeps
        // writing into the same renamed folder.
        let mut top_map = HashMap::new();
        for c in &comps {
            let top = &c[0];
            if top_map.contains_key(top) {
                continue;
            }
            let target = dest_root.join(top);
            let mapped = if policy == ConflictPolicy::Rename && std::fs::symlink_metadata(&target).is_ok() {
                unique_name(&target).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or(top.clone())
            } else {
                top.clone()
            };
            top_map.insert(top.clone(), mapped);
        }
        let total_bytes = entries.iter().map(|e| e.size()).sum();
        let files = entries
            .iter()
            .map(|e| {
                let n = match e.kind {
                    EntryKind::File { size, .. } => block_count(size, block_size),
                    EntryKind::Dir => 0,
                };
                IncomingFile::new(n, Bitmap::new(n), verify_after_write)
            })
            .collect();
        let mh = manifest_hash(&entries, block_size);
        let manifest_json = manifest_raw(&entries);
        let inc = Incoming {
            id,
            peer,
            peer_name,
            entries,
            comps,
            block_size,
            index_file: index_dir.join(format!("{}.json", id.to_hex())),
            dest_root,
            partial_dir,
            top_map,
            files,
            total_bytes,
            bytes_done: 0,
            policy,
            verify_after_write,
            fsync,
            manifest_hash: mh,
            started_ms: crate::util::now_unix_ms(),
            errors: Vec::new(),
            last_file: String::new(),
            dirty: true,
            last_save: Instant::now(),
            cleaned: false,
            manifest_json,
            saves: Arc::default(),
            save_seq: 0,
        };
        let idx = IncomingIndex { state_file: inc.partial_dir.join("state.json") };
        crate::util::atomic_write(&inc.index_file, &serde_json::to_vec(&idx).expect("idx"), false)?;
        Ok(inc)
    }

    /// Restore from a saved state file. Block maps are trusted only if the `.part` file
    /// still exists with the expected size.
    pub fn restore(st: IncomingState, policy: ConflictPolicy, verify: bool, fsync: bool, index_dir: &Path) -> Result<Incoming, String> {
        let comps = crate::transfer::validate_manifest(&st.entries, st.entries.iter().map(|e| e.size()).sum())?;
        let partial_dir = st.dest_root.join(PARTIAL_DIR).join(st.id.to_hex());
        let mut inc = Incoming {
            id: st.id,
            peer: st.peer,
            peer_name: st.peer_name,
            comps,
            block_size: st.block_size,
            index_file: index_dir.join(format!("{}.json", st.id.to_hex())),
            partial_dir,
            top_map: st.top_map,
            files: Vec::new(),
            total_bytes: st.entries.iter().map(|e| e.size()).sum(),
            bytes_done: 0,
            policy,
            verify_after_write: verify,
            fsync,
            manifest_hash: st.manifest_hash,
            started_ms: st.started_ms,
            errors: Vec::new(),
            last_file: String::new(),
            dirty: false,
            last_save: Instant::now(),
            cleaned: false,
            manifest_json: manifest_raw(&st.entries),
            saves: Arc::default(),
            save_seq: 0,
            dest_root: st.dest_root,
            entries: st.entries,
        };
        if manifest_hash(&inc.entries, inc.block_size) != inc.manifest_hash {
            return Err("saved state manifest mismatch".into());
        }
        let done: HashMap<u32, Vec<(u64, u64)>> = st.done.into_iter().collect();
        let finished: std::collections::HashSet<u32> = st.finished.into_iter().collect();
        let failed: HashMap<u32, String> = st.failed.into_iter().collect();
        for (i, e) in inc.entries.iter().enumerate() {
            let i32_ = i as u32;
            let n = match e.kind {
                EntryKind::File { size, .. } => block_count(size, inc.block_size),
                EntryKind::Dir => 0,
            };
            let part_ok = std::fs::metadata(inc.partial_dir.join(format!("{i}.part"))).map(|m| m.len() == e.size()).unwrap_or(false);
            let bm = if part_ok { Bitmap::from_ranges(n, done.get(&i32_).map(|v| v.as_slice()).unwrap_or(&[])) } else { Bitmap::new(n) };
            let mut f = IncomingFile::new(n, bm, verify);
            f.finished = finished.contains(&i32_);
            f.failed = failed.get(&i32_).cloned();
            inc.files.push(f);
        }
        inc.recount();
        Ok(inc)
    }

    fn recount(&mut self) {
        let mut b = 0u64;
        for (i, f) in self.files.iter().enumerate() {
            let size = self.entries[i].size();
            if f.finished {
                b += size;
            } else {
                for (s, e) in f.done.to_ranges() {
                    for k in s..e {
                        b += block_len(size, self.block_size, k) as u64;
                    }
                }
            }
        }
        self.bytes_done = b;
    }

    pub fn to_state(&self) -> IncomingState {
        IncomingState {
            id: self.id,
            peer: self.peer,
            peer_name: self.peer_name.clone(),
            entries: self.entries.clone(),
            block_size: self.block_size,
            dest_root: self.dest_root.clone(),
            top_map: self.top_map.clone(),
            done: self
                .files
                .iter()
                .enumerate()
                .filter(|(_, f)| !f.finished && f.done.count() > 0)
                .map(|(i, f)| (i as u32, f.done.to_ranges()))
                .collect(),
            finished: self.files.iter().enumerate().filter(|(_, f)| f.finished).map(|(i, _)| i as u32).collect(),
            failed: self.files.iter().enumerate().filter_map(|(i, f)| f.failed.clone().map(|e| (i as u32, e))).collect(),
            manifest_hash: self.manifest_hash,
            started_ms: self.started_ms,
        }
    }

    /// Copy what `state.json` needs. Cheap enough to run under the lock: bitmaps of
    /// partially received files plus a few small vectors; the manifest is shared.
    pub fn snapshot(&mut self) -> StateSnapshot {
        self.save_seq += 1;
        self.dirty = false;
        self.last_save = Instant::now();
        let mut sync = Vec::new();
        for (i, f) in self.files.iter_mut().enumerate() {
            if f.unsynced {
                f.unsynced = false;
                sync.push((f.handle.clone(), self.partial_dir.join(format!("{i}.part"))));
            }
        }
        StateSnapshot {
            seq: self.save_seq,
            saves: self.saves.clone(),
            path: self.partial_dir.join("state.json"),
            id: self.id,
            peer: self.peer,
            peer_name: self.peer_name.clone(),
            manifest: self.manifest_json.clone(),
            block_size: self.block_size,
            dest_root: self.dest_root.clone(),
            top_map: self.top_map.clone(),
            partial: self
                .files
                .iter()
                .enumerate()
                .filter(|(_, f)| !f.finished && f.done.count() > 0)
                .map(|(i, f)| (i as u32, f.done.clone()))
                .collect(),
            finished: self.files.iter().enumerate().filter(|(_, f)| f.finished).map(|(i, _)| i as u32).collect(),
            failed: self.files.iter().enumerate().filter_map(|(i, f)| f.failed.clone().map(|e| (i as u32, e))).collect(),
            manifest_hash: self.manifest_hash,
            started_ms: self.started_ms,
            sync,
        }
    }

    /// Sync recorded `.part` data and write `state.json` now (on the calling thread).
    pub fn save_state(&mut self) -> std::io::Result<()> {
        if self.cleaned {
            return Ok(());
        }
        self.snapshot().write()
    }

    /// A snapshot to write if the state is dirty and at least `secs` have passed since the
    /// last save. Write it with [`StateSnapshot::write`] on a blocking thread.
    pub fn snapshot_if_due(&mut self, secs: f64) -> Option<StateSnapshot> {
        if !self.cleaned && self.dirty && self.last_save.elapsed().as_secs_f64() >= secs {
            Some(self.snapshot())
        } else {
            None
        }
    }

    /// Save if dirty and at least `secs` have passed since the last save.
    pub fn maybe_save(&mut self, secs: f64) {
        if let Some(s) = self.snapshot_if_due(secs) {
            if let Err(e) = s.write() {
                tracing::warn!("cannot save transfer state: {e}");
            }
        }
    }

    /// Files that failed on this side, with the reason (reported again on resume so a
    /// restarted sender knows them).
    pub fn failed_list(&self) -> Vec<(u32, String)> {
        self.files.iter().enumerate().filter_map(|(i, f)| f.failed.clone().map(|e| (i as u32, e))).collect()
    }

    /// Number of blocks still missing in files that are neither finished nor failed.
    pub fn missing_blocks(&self) -> u64 {
        self.files
            .iter()
            .enumerate()
            .filter(|(i, f)| !f.finished && f.failed.is_none() && self.entries[*i].is_file())
            .map(|(_, f)| f.nblocks - f.done.count())
            .sum()
    }

    /// Record that storing data for `file` failed on this side. Returns the message to
    /// report, or `None` if the file was already finished or failed.
    pub fn fail_file(&mut self, file: u32, error: &str) -> Option<String> {
        let f = self.files.get_mut(file as usize)?;
        if f.finished || f.failed.is_some() {
            return None;
        }
        f.failed = Some(error.to_string());
        f.handle = None;
        self.dirty = true;
        let p = self.entries[file as usize].path.clone();
        self.errors.push(format!("{p}: {error}"));
        Some(error.to_string())
    }

    /// Files to skip and partial maps to report in `Accept`. Failed files are skipped
    /// too (the sender must not send them again); they are reported with `FileFailed`.
    pub fn resume_info(&self) -> (Vec<u32>, Vec<PartialFile>) {
        let skip = self
            .files
            .iter()
            .enumerate()
            .filter(|(i, f)| f.finished || f.failed.is_some() || !self.entries[*i].is_file())
            .map(|(i, _)| i as u32)
            .collect();
        let partial = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| !f.finished && f.failed.is_none() && f.done.count() > 0)
            .map(|(i, f)| PartialFile { file: i as u32, done: f.done.to_ranges() })
            .collect();
        (skip, partial)
    }

    pub fn is_complete(&self) -> bool {
        self.files.iter().enumerate().all(|(i, f)| f.finished || f.failed.is_some() || !self.entries[i].is_file())
    }

    pub fn done_files(&self) -> u32 {
        self.files.iter().enumerate().filter(|(i, f)| f.finished && self.entries[*i].is_file()).count() as u32
    }
    pub fn failed_files(&self) -> u32 {
        self.files.iter().filter(|f| f.failed.is_some()).count() as u32
    }
    pub fn file_count(&self) -> u32 {
        self.entries.iter().filter(|e| e.is_file()).count() as u32
    }

    fn final_comps(&self, i: usize) -> Vec<String> {
        let mut c = self.comps[i].clone();
        if let Some(m) = self.top_map.get(&c[0]) {
            c[0] = m.clone();
        }
        c
    }

    /// Location of the transfer's top-level items, for display.
    pub fn display_location(&self) -> String {
        self.dest_root.display().to_string()
    }

    /// Create directories and empty files. Returns indexes of files completed by this.
    pub fn prepare(&mut self) -> Vec<u32> {
        let mut done = Vec::new();
        for i in 0..self.entries.len() {
            if self.files[i].finished || self.files[i].failed.is_some() {
                continue;
            }
            match self.entries[i].kind {
                EntryKind::Dir => {
                    let c = self.final_comps(i);
                    match place_under(&self.dest_root, &c, true).and_then(|p| match std::fs::symlink_metadata(&p) {
                        Ok(m) if m.is_dir() => Ok(()),
                        Ok(_) => Err(crate::pathsafe::PathError::BadComponent(p.display().to_string())),
                        Err(_) => std::fs::create_dir(&p)
                            .map(|_| crate::util::fix_owner(&p))
                            .map_err(|_| crate::pathsafe::PathError::BadComponent(p.display().to_string())),
                    }) {
                        Ok(()) => self.files[i].finished = true,
                        Err(e) => {
                            self.files[i].failed = Some(e.to_string());
                            self.errors.push(format!("{}: {e}", self.entries[i].path));
                        }
                    }
                }
                EntryKind::File { size: 0, .. } => match self.finalize(i as u32) {
                    Ok(_) => done.push(i as u32),
                    Err(e) => {
                        self.files[i].failed = Some(e.clone());
                        self.errors.push(format!("{}: {e}", self.entries[i].path));
                    }
                },
                _ => {}
            }
        }
        self.dirty = true;
        done
    }

    /// Validate a block header and return the file handle to write to.
    /// `Ok(None)` means the block is already present.
    pub fn begin_block(&mut self, h: &BlockHeader) -> Result<Option<Arc<File>>, BlockError> {
        let fi = h.file as usize;
        let e = self.entries.get(fi).ok_or(BlockError::Protocol("file index out of range"))?;
        let EntryKind::File { size, .. } = e.kind else { return Err(BlockError::Protocol("block for a directory")) };
        let f = &self.files[fi];
        if h.block >= f.nblocks {
            return Err(BlockError::Protocol("block index out of range"));
        }
        if h.len != block_len(size, self.block_size, h.block) {
            return Err(BlockError::Protocol("wrong block length"));
        }
        if f.finished || f.failed.is_some() || f.done.get(h.block) {
            return Ok(None);
        }
        if let Some(hd) = &f.handle {
            return Ok(Some(hd.clone()));
        }
        let p = self.partial_dir.join(format!("{fi}.part"));
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&p)?;
        crate::util::fix_owner(&p);
        if file.metadata()?.len() != size {
            file.set_len(size)?;
        }
        let a = Arc::new(file);
        self.files[fi].handle = Some(a.clone());
        self.last_file = e.path.clone();
        Ok(Some(a))
    }

    /// Record a block that has been verified and written.
    pub fn complete_block(&mut self, h: &BlockHeader) -> BlockOutcome {
        let f = &mut self.files[h.file as usize];
        if !f.done.set(h.block) {
            return BlockOutcome::Duplicate;
        }
        if let Some(hs) = &mut f.hashes {
            hs[h.block as usize] = Some(h.hash);
        }
        f.unsynced = true;
        self.bytes_done += h.len as u64;
        self.dirty = true;
        if f.done.is_full() {
            BlockOutcome::FileComplete(h.file)
        } else {
            BlockOutcome::Stored
        }
    }

    /// Finalise a completed file: optional verify and fsync, timestamps, then move it
    /// into place according to the conflict policy. Returns the final path (or `None`
    /// if the file was skipped). Runs entirely under `&mut self`; the node uses
    /// [`Incoming::begin_finalize`] / [`Incoming::end_finalize`] to keep the heavy part
    /// outside its lock.
    pub fn finalize(&mut self, file: u32) -> Result<Option<PathBuf>, String> {
        let job = self.begin_finalize(file)?;
        let r = job.run();
        self.end_finalize(file, &r);
        r.map_err(|e| e.to_string())
    }

    /// Take what finalising `file` needs. The file's bitmap is full, so no other writer
    /// touches it until [`Incoming::end_finalize`].
    pub fn begin_finalize(&mut self, file: u32) -> Result<FinalizeJob, String> {
        let i = file as usize;
        let EntryKind::File { size, mtime_ns, executable } = self.entries.get(i).ok_or("file index out of range")?.kind else {
            return Err("not a file".into());
        };
        let part = self.partial_dir.join(format!("{i}.part"));
        let handle = match self.files[i].handle.take() {
            Some(h) => h,
            None => {
                let f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&part).map_err(|e| e.to_string())?;
                if size == 0 {
                    f.set_len(0).map_err(|e| e.to_string())?;
                }
                Arc::new(f)
            }
        };
        Ok(FinalizeJob {
            file,
            handle,
            part,
            size,
            mtime_ns,
            executable,
            block_size: self.block_size,
            hashes: if self.verify_after_write { self.files[i].hashes.clone() } else { None },
            fsync: self.fsync,
            dest_root: self.dest_root.clone(),
            comps: self.final_comps(i),
            policy: self.policy,
        })
    }

    /// Record the outcome of a [`FinalizeJob`]. A verification failure forgets the file's
    /// blocks so they are requested again; other errors are left to the caller
    /// (see [`Incoming::fail_file`]).
    pub fn end_finalize(&mut self, file: u32, r: &Result<Option<PathBuf>, FinalizeError>) {
        let i = file as usize;
        match r {
            Ok(_) => {
                self.files[i].finished = true;
                self.files[i].unsynced = false;
                self.dirty = true;
                self.last_file = self.entries[i].path.clone();
            }
            Err(FinalizeError::Verify(_)) => {
                self.files[i].done = Bitmap::new(self.files[i].nblocks);
                self.recount();
                self.dirty = true;
            }
            Err(FinalizeError::Other(_)) => {}
        }
    }

    /// Release all open handles (on interruption).
    pub fn close_handles(&mut self) {
        for f in &mut self.files {
            f.handle = None;
        }
    }

    /// Remove partial data and the restart index.
    pub fn cleanup(&mut self) {
        self.saves.lock().unwrap().cleaned = true;
        self.cleaned = true;
        self.dirty = false;
        self.close_handles();
        let _ = std::fs::remove_dir_all(&self.partial_dir);
        let _ = std::fs::remove_file(&self.index_file);
        // Remove the .tshare-partial folder if it is now empty.
        if let Some(parent) = self.partial_dir.parent() {
            let _ = std::fs::remove_dir(parent);
        }
    }
}

/// Verify a block payload against its header hash.
pub fn verify_block(h: &BlockHeader, data: &[u8]) -> Result<(), BlockError> {
    if blake3::hash(data).as_bytes() != &h.hash {
        return Err(BlockError::Hash(h.file, h.block));
    }
    Ok(())
}

/// Load all saved incoming states listed in `index_dir`.
pub fn load_saved(index_dir: &Path) -> Vec<IncomingState> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(index_dir) else { return out };
    for e in rd.flatten() {
        let Ok(b) = std::fs::read(e.path()) else { continue };
        let Ok(idx) = serde_json::from_slice::<IncomingIndex>(&b) else { continue };
        match std::fs::read(&idx.state_file).ok().and_then(|b| serde_json::from_slice::<IncomingState>(&b).ok()) {
            Some(st) => out.push(st),
            None => {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::EntryKind;

    fn file(p: &str, size: u64) -> Entry {
        Entry { path: p.into(), kind: EntryKind::File { size, mtime_ns: Some(1_600_000_000_000_000_000), executable: false } }
    }

    fn mk(dest: &Path, idx: &Path, entries: Vec<Entry>, bs: u32, policy: ConflictPolicy) -> Incoming {
        let total = entries.iter().map(|e| e.size()).sum();
        let comps = crate::transfer::validate_manifest(&entries, total).unwrap();
        Incoming::new(
            TransferId([1; 16]),
            DeviceId([2; 32]),
            "peer".into(),
            entries,
            comps,
            bs,
            dest.to_path_buf(),
            policy,
            true,
            false,
            idx,
        )
        .unwrap()
    }

    fn put(inc: &mut Incoming, file: u32, block: u64, data: &[u8]) -> BlockOutcome {
        let h = BlockHeader { file, block, len: data.len() as u32, hash: *blake3::hash(data).as_bytes() };
        verify_block(&h, data).unwrap();
        let hd = inc.begin_block(&h).unwrap();
        match hd {
            Some(f) => {
                crate::util::write_all_at(&f, data, block * inc.block_size as u64).unwrap();
                inc.complete_block(&h)
            }
            None => BlockOutcome::Duplicate,
        }
    }

    #[test]
    fn full_flow_with_dirs_empty_and_conflict() {
        let d = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("top")).unwrap(); // existing folder -> renamed
        let entries = vec![
            Entry { path: "top".into(), kind: EntryKind::Dir },
            Entry { path: "top/emptydir".into(), kind: EntryKind::Dir },
            file("top/empty.txt", 0),
            file("top/data.bin", 70_000),
        ];
        let mut inc = mk(d.path(), idx.path(), entries, 65536, ConflictPolicy::Rename);
        assert_eq!(inc.top_map["top"], "top (1)");
        let done = inc.prepare();
        assert_eq!(done, vec![2]);
        assert!(d.path().join("top (1)/emptydir").is_dir());
        assert!(d.path().join("top (1)/empty.txt").is_file());
        let data: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        assert_eq!(put(&mut inc, 3, 1, &data[65536..]), BlockOutcome::Stored);
        assert_eq!(put(&mut inc, 3, 1, &data[65536..]), BlockOutcome::Duplicate);
        assert_eq!(put(&mut inc, 3, 0, &data[..65536]), BlockOutcome::FileComplete(3));
        let p = inc.finalize(3).unwrap().unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), data);
        assert!(inc.is_complete());
        assert_eq!(inc.bytes_done, 70_000);
        inc.cleanup();
        inc.save_state().unwrap();
        inc.maybe_save(0.0);
        assert!(!d.path().join(PARTIAL_DIR).exists());
        assert!(std::fs::read_dir(idx.path()).unwrap().next().is_none());
    }

    #[test]
    fn rejects_bad_blocks() {
        let d = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        let mut inc =
            mk(d.path(), idx.path(), vec![Entry { path: "d".into(), kind: EntryKind::Dir }, file("f", 100)], 65536, ConflictPolicy::Rename);
        let h = |file, block, len| BlockHeader { file, block, len, hash: [0; 32] };
        assert!(matches!(inc.begin_block(&h(5, 0, 100)), Err(BlockError::Protocol(_))));
        assert!(matches!(inc.begin_block(&h(0, 0, 100)), Err(BlockError::Protocol(_))));
        assert!(matches!(inc.begin_block(&h(1, 1, 100)), Err(BlockError::Protocol(_))));
        assert!(matches!(inc.begin_block(&h(1, 0, 99)), Err(BlockError::Protocol(_))));
        assert!(verify_block(&h(1, 0, 3), b"abc").is_err());
    }

    #[test]
    fn save_restore_resume() {
        let d = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        let data = vec![7u8; 65536 * 3];
        let mut inc = mk(d.path(), idx.path(), vec![file("big", data.len() as u64), file("small", 3)], 65536, ConflictPolicy::Overwrite);
        inc.prepare();
        put(&mut inc, 0, 0, &data[..65536]);
        put(&mut inc, 0, 2, &data[131072..]);
        assert_eq!(put(&mut inc, 1, 0, b"abc"), BlockOutcome::FileComplete(1));
        inc.finalize(1).unwrap();
        inc.save_state().unwrap();
        // The snapshot writer produces exactly the documented `IncomingState` layout.
        let written: serde_json::Value = serde_json::from_slice(&std::fs::read(inc.partial_dir.join("state.json")).unwrap()).unwrap();
        assert_eq!(written, serde_json::to_value(inc.to_state()).unwrap());
        // An older snapshot never overwrites a newer one.
        let old = inc.snapshot();
        put(&mut inc, 0, 1, &data[65536..131072]);
        let new = inc.snapshot();
        new.write().unwrap();
        old.write().unwrap();
        let after: IncomingState = serde_json::from_slice(&std::fs::read(inc.partial_dir.join("state.json")).unwrap()).unwrap();
        assert_eq!(after.done, vec![(0, vec![(0, 3)])]);
        // Undo the extra block for the rest of the test.
        inc.files[0].done = Bitmap::from_ranges(3, &[(0, 1), (2, 3)]);
        inc.recount();
        inc.save_state().unwrap();
        inc.close_handles();
        drop(inc);

        let saved = load_saved(idx.path());
        assert_eq!(saved.len(), 1);
        let mut r = Incoming::restore(saved[0].clone(), ConflictPolicy::Overwrite, true, false, idx.path()).unwrap();
        let (skip, partial) = r.resume_info();
        assert_eq!(skip, vec![1]);
        assert_eq!(partial, vec![PartialFile { file: 0, done: vec![(0, 1), (2, 3)] }]);
        assert_eq!(r.bytes_done, 65536 * 2 + 3);
        assert_eq!(put(&mut r, 0, 1, &data[65536..131072]), BlockOutcome::FileComplete(0));
        let p = r.finalize(0).unwrap().unwrap();
        assert_eq!(std::fs::read(p).unwrap(), data);
        assert!(r.is_complete());

        // A missing .part file invalidates the saved block map.
        let mut st = saved[0].clone();
        st.id = TransferId([9; 16]);
        let r2 = Incoming::restore(st, ConflictPolicy::Overwrite, false, false, idx.path()).unwrap();
        assert_eq!(r2.files[0].done.count(), 0);
    }

    #[test]
    fn skip_policy_keeps_existing() {
        let d = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("f"), b"old").unwrap();
        let mut inc = mk(d.path(), idx.path(), vec![file("f", 3)], 65536, ConflictPolicy::Skip);
        assert_eq!(put(&mut inc, 0, 0, b"new"), BlockOutcome::FileComplete(0));
        assert_eq!(inc.finalize(0).unwrap(), None);
        assert_eq!(std::fs::read(d.path().join("f")).unwrap(), b"old");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinked_destination() {
        let d = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        // Attacker-controlled name collides with an existing symlink to elsewhere.
        std::os::unix::fs::symlink(outside.path(), d.path().join("evil")).unwrap();
        let mut inc = mk(d.path(), idx.path(), vec![file("evil/x", 1)], 65536, ConflictPolicy::Overwrite);
        assert_eq!(put(&mut inc, 0, 0, b"z"), BlockOutcome::FileComplete(0));
        assert!(inc.finalize(0).is_err());
        assert!(!outside.path().join("x").exists());
    }
}
