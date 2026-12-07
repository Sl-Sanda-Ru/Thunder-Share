//! Persistent settings and on-disk locations.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::pathsafe::ConflictPolicy;
use crate::proto::{DEFAULT_BLOCK_SIZE, DEFAULT_TCP_PORT, DISCOVERY_PORT};

/// Which network interfaces may be used for discovery and connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum NetworkMode {
    /// Only Thunderbolt / USB4 host-to-host adapters (secure default).
    #[default]
    ThunderboltOnly,
    /// Thunderbolt plus ordinary Ethernet / Wi-Fi / loopback (fallback and development).
    AllInterfaces,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub device_name: String,
    pub download_dir: PathBuf,
    pub conflict_policy: ConflictPolicy,
    pub network_mode: NetworkMode,
    pub tcp_port: u16,
    pub discovery_port: u16,
    /// Enable UDP discovery beacons.
    pub discovery: bool,
    /// Parallel data connections per outgoing transfer.
    pub streams: u8,
    /// Block size for outgoing transfers.
    pub block_size: u32,
    /// Accept offers from paired devices without asking.
    pub auto_accept_trusted: bool,
    /// Trust a device automatically when it connects over a Thunderbolt/USB4 link
    /// (no code comparison). The physical cable stands in for user verification.
    pub auto_pair: bool,
    /// Also auto-trust devices connecting over Ethernet/Wi-Fi/loopback. Insecure on shared networks.
    pub auto_pair_any_network: bool,
    /// Re-read every received file and compare with the sender's block hashes.
    pub verify_after_write: bool,
    /// fsync each received file before it is moved into place.
    pub fsync_files: bool,
    /// Automatically resume interrupted outgoing transfers when the peer returns.
    pub auto_resume: bool,
    /// Include hidden files when sending folders.
    pub include_hidden: bool,
    pub theme: Theme,
    pub notifications: bool,
    pub history_limit: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            device_name: default_device_name(),
            download_dir: default_download_dir(),
            conflict_policy: ConflictPolicy::Rename,
            network_mode: NetworkMode::ThunderboltOnly,
            tcp_port: DEFAULT_TCP_PORT,
            discovery_port: DISCOVERY_PORT,
            discovery: true,
            streams: 4,
            block_size: DEFAULT_BLOCK_SIZE,
            auto_accept_trusted: false,
            auto_pair: true,
            auto_pair_any_network: false,
            verify_after_write: false,
            fsync_files: false,
            auto_resume: true,
            include_hidden: true,
            theme: Theme::System,
            notifications: true,
            history_limit: 500,
        }
    }
}

impl Settings {
    pub fn load(paths: &Paths) -> Settings {
        match std::fs::read(paths.settings_file()) {
            Ok(b) => match serde_json::from_slice::<Settings>(&b) {
                Ok(s) => s.sanitized(),
                Err(e) => {
                    tracing::warn!("settings file unreadable ({e}); using defaults");
                    Settings::default()
                }
            },
            Err(_) => Settings::default(),
        }
    }
    pub fn save(&self, paths: &Paths) -> std::io::Result<()> {
        let b = serde_json::to_vec_pretty(self).expect("settings serialize");
        crate::util::atomic_write(&paths.settings_file(), &b, false)
    }
    /// Clamp values loaded from disk into safe ranges.
    pub fn sanitized(mut self) -> Settings {
        self.streams = self.streams.clamp(1, crate::proto::MAX_STREAMS);
        if !(crate::proto::MIN_BLOCK_SIZE..=crate::proto::MAX_BLOCK_SIZE).contains(&self.block_size) || !self.block_size.is_power_of_two() {
            self.block_size = DEFAULT_BLOCK_SIZE;
        }
        if self.device_name.trim().is_empty() {
            self.device_name = default_device_name();
        }
        self.device_name = truncate_utf8(self.device_name.trim(), crate::proto::MAX_NAME_BYTES).to_string();
        if self.download_dir.as_os_str().is_empty() {
            self.download_dir = default_download_dir();
        }
        self.history_limit = self.history_limit.clamp(10, 100_000);
        self
    }
}

pub fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut i = max;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    &s[..i]
}

pub fn default_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "thunder-share device".to_string())
}

pub fn default_download_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("TSHARE_DOWNLOAD_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    directories::UserDirs::new()
        .and_then(|u| u.download_dir().map(|d| d.join("Thunder Share")))
        .or_else(|| directories::BaseDirs::new().map(|b| b.home_dir().join("Thunder Share")))
        .unwrap_or_else(|| PathBuf::from("Thunder Share"))
}

/// On-disk locations. Override the root with `TSHARE_HOME` (useful for tests and for
/// running several instances on one machine).
#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
}

impl Paths {
    pub fn from_env() -> Paths {
        if let Some(h) = std::env::var_os("TSHARE_HOME") {
            return Paths::at(Path::new(&h));
        }
        if let (Some(c), Some(d)) = (std::env::var_os("TSHARE_CONFIG_DIR"), std::env::var_os("TSHARE_DATA_DIR")) {
            return Paths { config_dir: PathBuf::from(c), data_dir: PathBuf::from(d) };
        }
        match directories::ProjectDirs::from("", "", "thunder-share") {
            Some(p) => Paths { config_dir: p.config_dir().to_path_buf(), data_dir: p.data_local_dir().to_path_buf() },
            None => Paths::at(Path::new(".thunder-share")),
        }
    }
    pub fn at(root: &Path) -> Paths {
        Paths { config_dir: root.join("config"), data_dir: root.join("data") }
    }
    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.json")
    }
    pub fn identity_dir(&self) -> PathBuf {
        self.config_dir.join("identity")
    }
    pub fn trust_file(&self) -> PathBuf {
        self.config_dir.join("trusted_devices.json")
    }
    pub fn history_file(&self) -> PathBuf {
        self.data_dir.join("history.json")
    }
    pub fn incoming_dir(&self) -> PathBuf {
        self.data_dir.join("incoming")
    }
    pub fn outgoing_dir(&self) -> PathBuf {
        self.data_dir.join("outgoing")
    }
    pub fn ensure(&self) -> std::io::Result<()> {
        for d in [&self.config_dir, &self.data_dir, &self.identity_dir(), &self.incoming_dir(), &self.outgoing_dir()] {
            std::fs::create_dir_all(d)?;
            crate::util::fix_owner(d);
        }
        Ok(())
    }
}

/// Pretty JSON form of the settings (for display).
pub fn to_pretty_json(s: &Settings) -> String {
    serde_json::to_string_pretty(s).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip_and_sanitize() {
        let d = tempfile::tempdir().unwrap();
        let p = Paths::at(d.path());
        p.ensure().unwrap();
        let mut s = Settings { streams: 99, block_size: 12345, device_name: "  ".into(), ..Default::default() };
        s.save(&p).unwrap();
        let l = Settings::load(&p);
        assert_eq!(l.streams, crate::proto::MAX_STREAMS);
        assert_eq!(l.block_size, DEFAULT_BLOCK_SIZE);
        assert!(!l.device_name.is_empty());
        s.streams = 2;
        s.block_size = 1 << 20;
        s.save(&p).unwrap();
        let l = Settings::load(&p);
        assert_eq!((l.streams, l.block_size), (2, 1 << 20));
        assert_eq!(truncate_utf8("héllo", 2), "h");
    }
}
