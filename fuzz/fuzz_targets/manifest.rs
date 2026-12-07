#![no_main]
use tshare_core::proto::{Entry, EntryKind};
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let Ok(s) = std::str::from_utf8(data) else { return };
    let entries: Vec<Entry> = s
        .split('\n')
        .take(64)
        .enumerate()
        .map(|(i, p)| Entry { path: p.to_string(), kind: if i % 2 == 0 { EntryKind::Dir } else { EntryKind::File { size: 1, mtime_ns: None, executable: false } } })
        .collect();
    let total = entries.iter().map(|e| e.size()).sum();
    if let Ok(comps) = tshare_core::transfer::validate_manifest(&entries, total) {
        for c in comps {
            for part in c {
                assert!(part != ".." && part != "." && !part.is_empty() && !part.contains('/'));
            }
        }
    }
});
