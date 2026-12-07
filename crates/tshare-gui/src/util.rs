//! Small formatting and OS helpers that do not touch application state.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use tshare_core::util::fmt_duration;

/// Elapsed time for humans: "0.84 s", "12.3 s", "4m 05s", "1h 02m 05s".
pub fn fmt_elapsed(ms: u64) -> String {
    match ms {
        0..=9_999 => format!("{:.2} s", ms as f64 / 1000.0),
        10_000..=59_999 => format!("{:.1} s", ms as f64 / 1000.0),
        _ => fmt_duration(Duration::from_millis(ms)),
    }
}

/// "just now", "5 min ago", "3 h ago", "2 days ago".
pub fn ago(ms: u64) -> String {
    let d = tshare_core::util::now_unix_ms().saturating_sub(ms) / 1000;
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", d / 60),
        3600..=86_399 => format!("{} h ago", d / 3600),
        _ => format!("{} days ago", d / 86_400),
    }
}

/// Append `add` to `list`, skipping paths that are already present (in linear time).
pub fn merge_unique(list: &mut Vec<PathBuf>, add: Vec<PathBuf>) {
    let mut seen: HashSet<PathBuf> = list.iter().cloned().collect();
    for p in add {
        if seen.insert(p.clone()) {
            list.push(p);
        }
    }
}

/// Open a folder or file with the system file manager. The child is reaped on a helper
/// thread so it never lingers as a zombie process.
pub fn open_path(p: &str) {
    #[cfg(windows)]
    let program = "explorer";
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(not(any(windows, target_os = "macos")))]
    let program = "xdg-open";
    match std::process::Command::new(program).arg(p).spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => tracing::warn!("cannot open {p}: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_format() {
        assert_eq!(fmt_elapsed(840), "0.84 s");
        assert_eq!(fmt_elapsed(12_345), "12.3 s");
        assert_eq!(fmt_elapsed(245_000), "4m 05s");
        assert_eq!(fmt_elapsed(3_725_000), "1h 02m 05s");
    }

    #[test]
    fn merge_keeps_order_and_drops_duplicates() {
        let mut v = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        merge_unique(&mut v, vec![PathBuf::from("/b"), PathBuf::from("/c"), PathBuf::from("/c"), PathBuf::from("/a")]);
        assert_eq!(v, vec![PathBuf::from("/a"), PathBuf::from("/b"), PathBuf::from("/c")]);
    }
}
