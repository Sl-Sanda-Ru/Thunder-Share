//! Path validation and safe placement of received files.
//!
//! Remote peers send relative `/`-separated UTF-8 paths. Before anything touches the
//! filesystem, each path is checked here.
//!
//! * Traversal attempts are rejected outright: absolute paths, `..`, `.`, empty
//!   components, NUL, back-slashes, drive or UNC prefixes.
//! * Names that are legal on the sender but not on the local OS are sanitised. On
//!   Windows that means reserved characters, reserved device names and trailing
//!   dots or spaces.
//! * Placement under the download root never follows symbolic links or junctions.

use std::io;
use std::path::{Component, Path, PathBuf};

use crate::proto::MAX_PATH_BYTES;

/// Maximum directory depth accepted from a peer.
pub const MAX_DEPTH: usize = 128;
/// Maximum length of a single name component in bytes.
pub const MAX_COMPONENT_BYTES: usize = 255;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    #[error("empty path")]
    Empty,
    #[error("path too long")]
    TooLong,
    #[error("path too deep")]
    TooDeep,
    #[error("absolute path not allowed")]
    Absolute,
    #[error("invalid path component {0:?}")]
    BadComponent(String),
    #[error("path escapes the destination folder")]
    Traversal,
    #[error("refusing to write through a symbolic link: {0}")]
    Symlink(String),
}

/// Validate a relative path received from a peer and split it into local-safe components.
pub fn validate_remote_path(p: &str) -> Result<Vec<String>, PathError> {
    if p.is_empty() {
        return Err(PathError::Empty);
    }
    if p.len() > MAX_PATH_BYTES {
        return Err(PathError::TooLong);
    }
    if p.starts_with('/') || p.starts_with('\\') {
        return Err(PathError::Absolute);
    }
    // Drive-letter prefix like "C:" anywhere in the first component.
    let b = p.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return Err(PathError::Absolute);
    }
    let mut out = Vec::new();
    for comp in p.split('/') {
        if comp.is_empty() || comp == "." || comp == ".." {
            return Err(if comp == ".." { PathError::Traversal } else { PathError::BadComponent(comp.into()) });
        }
        if comp.contains('\0') || comp.contains('\\') {
            return Err(PathError::BadComponent(comp.into()));
        }
        if comp.len() > MAX_COMPONENT_BYTES {
            return Err(PathError::TooLong);
        }
        let s = sanitize_component(comp);
        if s.is_empty() || s == "." || s == ".." {
            return Err(PathError::BadComponent(comp.into()));
        }
        out.push(s);
    }
    if out.len() > MAX_DEPTH {
        return Err(PathError::TooDeep);
    }
    Ok(out)
}

/// Make one name component valid for the local OS.
pub fn sanitize_component(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| {
            if (c as u32) < 0x20 || c == '\u{7f}' || (cfg!(windows) && matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*')) {
                '_'
            } else {
                c
            }
        })
        .collect();
    if cfg!(windows) {
        while s.ends_with('.') || s.ends_with(' ') {
            s.pop();
        }
        if is_windows_reserved(&s) {
            s.push('_');
        }
    }
    s
}

/// Windows reserved device names (`CON`, `NUL`, `COM1`, `LPT9`, ... with any extension).
pub fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

/// Join validated components under `root`. Intermediate directories are created and
/// symlinks/junctions are refused. Returns the final path (which may not exist yet).
pub fn place_under(root: &Path, comps: &[String], create_parents: bool) -> Result<PathBuf, PathError> {
    let mut cur = root.to_path_buf();
    for (i, c) in comps.iter().enumerate() {
        cur.push(c);
        // Defence in depth: the pushed component must be a single normal component.
        let mut it = Path::new(c).components();
        match (it.next(), it.next()) {
            (Some(Component::Normal(_)), None) => {}
            _ => return Err(PathError::BadComponent(c.clone())),
        }
        let last = i + 1 == comps.len();
        match std::fs::symlink_metadata(&cur) {
            Ok(md) => {
                if md.file_type().is_symlink() {
                    return Err(PathError::Symlink(cur.display().to_string()));
                }
                if !last && !md.is_dir() {
                    return Err(PathError::BadComponent(c.clone()));
                }
            }
            Err(_) if !last && create_parents => match std::fs::create_dir(&cur) {
                Ok(()) => crate::util::fix_owner(&cur),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let md = std::fs::symlink_metadata(&cur).map_err(|_| PathError::BadComponent(c.clone()))?;
                    if md.file_type().is_symlink() || !md.is_dir() {
                        return Err(PathError::Symlink(cur.display().to_string()));
                    }
                }
                Err(_) => return Err(PathError::BadComponent(c.clone())),
            },
            Err(_) => {}
        }
    }
    if !cur.starts_with(root) {
        return Err(PathError::Traversal);
    }
    Ok(cur)
}

/// How to resolve a name clash in the destination folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
pub enum ConflictPolicy {
    /// Keep both: store the new item as `name (1).ext`.
    #[default]
    Rename,
    /// Replace the existing file.
    Overwrite,
    /// Keep the existing file and skip the incoming one.
    Skip,
}

/// Find a free variant of `path`: `stem (n).ext`.
pub fn unique_name(path: &Path) -> PathBuf {
    if std::fs::symlink_metadata(path).is_err() {
        return path.to_path_buf();
    }
    let parent = path.parent().unwrap_or(Path::new(""));
    let file_name = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = match file_name.rfind('.') {
        Some(i) if i > 0 => (file_name[..i].to_string(), file_name[i..].to_string()),
        _ => (file_name.clone(), String::new()),
    };
    for n in 1..100_000u32 {
        let cand = parent.join(format!("{stem} ({n}){ext}"));
        if std::fs::symlink_metadata(&cand).is_err() {
            return cand;
        }
    }
    parent.join(format!("{stem} ({}){ext}", crate::util::now_unix_ms()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_traversal() {
        for p in ["", "/etc/passwd", "\\x", "../x", "a/../../x", "a//b", "./a", "a/.", "C:/x", "c:x", "a\\..\\b", "a\0b"] {
            assert!(validate_remote_path(p).is_err(), "{p:?} should be rejected");
        }
        let long = "a/".repeat(MAX_DEPTH) + "b";
        assert!(validate_remote_path(&long).is_err());
        assert!(validate_remote_path(&"x".repeat(MAX_PATH_BYTES + 1)).is_err());
    }

    #[test]
    fn accepts_normal() {
        assert_eq!(validate_remote_path("a/b c/d.txt").unwrap(), vec!["a", "b c", "d.txt"]);
        assert_eq!(validate_remote_path("ünïcødé/文件.bin").unwrap().len(), 2);
        assert_eq!(validate_remote_path("..hidden").unwrap(), vec!["..hidden"]);
    }

    #[test]
    fn sanitizes() {
        assert_eq!(sanitize_component("a\u{1}b"), "a_b");
        if cfg!(windows) {
            assert_eq!(sanitize_component("a:b?"), "a_b_");
            assert_eq!(sanitize_component("CON.txt"), "CON.txt_");
            assert_eq!(sanitize_component("x. "), "x");
        }
        assert!(is_windows_reserved("com1.log"));
        assert!(is_windows_reserved("NUL"));
        assert!(!is_windows_reserved("console"));
    }

    #[test]
    fn placement_and_symlinks() {
        let d = tempfile::tempdir().unwrap();
        let p = place_under(d.path(), &["x".into(), "y".into(), "f".into()], true).unwrap();
        assert!(d.path().join("x/y").is_dir());
        assert_eq!(p, d.path().join("x/y/f"));
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(outside.path(), d.path().join("link")).unwrap();
            assert!(matches!(place_under(d.path(), &["link".into(), "f".into()], true), Err(PathError::Symlink(_))));
            std::os::unix::fs::symlink("/etc/passwd", d.path().join("lf")).unwrap();
            assert!(place_under(d.path(), &["lf".into()], true).is_err());
        }
    }

    #[test]
    fn unique_names() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("a.txt");
        assert_eq!(unique_name(&f), f);
        std::fs::write(&f, b"1").unwrap();
        assert_eq!(unique_name(&f), d.path().join("a (1).txt"));
        std::fs::write(d.path().join("a (1).txt"), b"1").unwrap();
        assert_eq!(unique_name(&f), d.path().join("a (2).txt"));
        let g = d.path().join("noext");
        std::fs::write(&g, b"1").unwrap();
        assert_eq!(unique_name(&g), d.path().join("noext (1)"));
    }
}
