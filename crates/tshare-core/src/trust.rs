//! Trusted (paired) device store.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::identity::DeviceId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub id: DeviceId,
    pub name: String,
    pub paired_at_ms: u64,
    pub last_seen_ms: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TrustFile {
    devices: BTreeMap<String, TrustedDevice>,
    /// Devices the user forgot: never trusted again by auto-pair, only by the code
    /// comparison (which removes them from this list). Value: when they were forgotten.
    #[serde(default)]
    no_auto_pair: BTreeMap<String, u64>,
}

#[derive(Debug)]
pub struct TrustStore {
    path: PathBuf,
    file: TrustFile,
}

impl TrustStore {
    pub fn load(path: PathBuf) -> TrustStore {
        let file = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<TrustFile>(&b).ok()).unwrap_or_default();
        TrustStore { path, file }
    }
    fn save(&self) {
        let b = serde_json::to_vec_pretty(&self.file).expect("serialize");
        if let Err(e) = crate::util::atomic_write(&self.path, &b, true) {
            tracing::error!("cannot save trust store: {e}");
        }
    }
    pub fn is_trusted(&self, id: &DeviceId) -> bool {
        self.file.devices.contains_key(&id.to_hex())
    }
    pub fn get(&self, id: &DeviceId) -> Option<&TrustedDevice> {
        self.file.devices.get(&id.to_hex())
    }
    /// Trust a device after the user compared pairing codes. Also lifts an auto-pair block.
    pub fn add(&mut self, id: DeviceId, name: &str) {
        let now = crate::util::now_unix_ms();
        self.file.no_auto_pair.remove(&id.to_hex());
        self.file.devices.insert(id.to_hex(), TrustedDevice { id, name: name.to_string(), paired_at_ms: now, last_seen_ms: now });
        self.save();
    }
    /// Trust a device through the auto-pair policy. Refused (returns false) for devices the
    /// user has forgotten.
    pub fn add_auto(&mut self, id: DeviceId, name: &str) -> bool {
        if self.is_auto_pair_blocked(&id) {
            return false;
        }
        let now = crate::util::now_unix_ms();
        self.file.devices.insert(id.to_hex(), TrustedDevice { id, name: name.to_string(), paired_at_ms: now, last_seen_ms: now });
        self.save();
        true
    }
    /// Remove a device and keep auto-pair from trusting it again.
    pub fn forget(&mut self, id: &DeviceId) -> bool {
        let r = self.file.devices.remove(&id.to_hex()).is_some();
        self.file.no_auto_pair.insert(id.to_hex(), crate::util::now_unix_ms());
        self.save();
        r
    }
    pub fn is_auto_pair_blocked(&self, id: &DeviceId) -> bool {
        self.file.no_auto_pair.contains_key(&id.to_hex())
    }
    pub fn remove(&mut self, id: &DeviceId) -> bool {
        let r = self.file.devices.remove(&id.to_hex()).is_some();
        if r {
            self.save();
        }
        r
    }
    pub fn touch(&mut self, id: &DeviceId, name: &str) {
        if let Some(d) = self.file.devices.get_mut(&id.to_hex()) {
            d.last_seen_ms = crate::util::now_unix_ms();
            if !name.is_empty() {
                d.name = name.to_string();
            }
            self.save();
        }
    }
    pub fn list(&self) -> Vec<TrustedDevice> {
        self.file.devices.values().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn persist() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.json");
        let id = DeviceId([5; 32]);
        {
            let mut s = TrustStore::load(p.clone());
            assert!(!s.is_trusted(&id));
            s.add(id, "laptop");
        }
        let mut s = TrustStore::load(p.clone());
        assert!(s.is_trusted(&id));
        assert_eq!(s.list()[0].name, "laptop");
        assert!(s.remove(&id));
        assert!(!TrustStore::load(p.clone()).is_trusted(&id));
    }

    #[test]
    fn forgotten_devices_need_code_pairing() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.json");
        let id = DeviceId([6; 32]);
        let mut s = TrustStore::load(p.clone());
        assert!(s.add_auto(id, "dock peer"));
        assert!(s.forget(&id));
        assert!(!s.is_trusted(&id));
        // The block survives a restart and stops auto-pair.
        let mut s = TrustStore::load(p.clone());
        assert!(s.is_auto_pair_blocked(&id));
        assert!(!s.add_auto(id, "dock peer"));
        assert!(!s.is_trusted(&id));
        // Code pairing lifts it.
        s.add(id, "dock peer");
        assert!(s.is_trusted(&id) && !s.is_auto_pair_blocked(&id));
        assert!(!TrustStore::load(p).is_auto_pair_blocked(&id));
    }
}
