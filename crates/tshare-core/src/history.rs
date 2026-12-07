//! Transfer history (local only, never transmitted).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    Outgoing,
    Incoming,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Completed,
    Cancelled,
    Rejected,
    Failed,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub transfer: String,
    pub direction: Direction,
    pub peer_name: String,
    pub peer_id: String,
    pub started_ms: u64,
    pub finished_ms: u64,
    pub files: u32,
    pub bytes: u64,
    pub outcome: Outcome,
    /// Average throughput in bytes/s over the active time.
    pub avg_rate: f64,
    /// Destination folder (incoming) or first source path (outgoing).
    pub location: String,
    pub message: String,
}

#[derive(Debug)]
pub struct History {
    path: PathBuf,
    entries: Vec<HistoryEntry>,
    limit: usize,
}

impl History {
    pub fn load(path: PathBuf, limit: usize) -> History {
        let entries = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Vec<HistoryEntry>>(&b).ok()).unwrap_or_default();
        History { path, entries, limit }
    }
    pub fn push(&mut self, e: HistoryEntry) {
        // Replace an earlier record of the same transfer (e.g. "Interrupted" then "Completed").
        self.entries.retain(|x| !(x.transfer == e.transfer && x.direction == e.direction));
        self.entries.push(e);
        if self.entries.len() > self.limit {
            let cut = self.entries.len() - self.limit;
            self.entries.drain(..cut);
        }
        let b = serde_json::to_vec_pretty(&self.entries).expect("serialize");
        if let Err(e) = crate::util::atomic_write(&self.path, &b, false) {
            tracing::warn!("cannot save history: {e}");
        }
    }
    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }
    pub fn clear(&mut self) {
        self.entries.clear();
        let _ = crate::util::atomic_write(&self.path, b"[]", false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn e(t: &str, o: Outcome) -> HistoryEntry {
        HistoryEntry {
            transfer: t.into(),
            direction: Direction::Incoming,
            peer_name: "p".into(),
            peer_id: "x".into(),
            started_ms: 0,
            finished_ms: 1,
            files: 1,
            bytes: 1,
            outcome: o,
            avg_rate: 0.0,
            location: String::new(),
            message: String::new(),
        }
    }
    #[test]
    fn limit_and_replace() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("h.json");
        let mut h = History::load(p.clone(), 2);
        h.push(e("a", Outcome::Interrupted));
        h.push(e("a", Outcome::Completed));
        assert_eq!(h.entries().len(), 1);
        h.push(e("b", Outcome::Completed));
        h.push(e("c", Outcome::Completed));
        let h = History::load(p, 2);
        assert_eq!(h.entries().iter().map(|x| x.transfer.as_str()).collect::<Vec<_>>(), vec!["b", "c"]);
    }
}
