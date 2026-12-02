//! WI-268: the user's trusted plugin signing keys (`~/.starriver/trusted-keys.json`).
//!
//! Trust is explicit: importing a public key trusts signatures made by it. The
//! store never auto-trusts anything; an invalid key is rejected at import time.

use base64::Engine;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// One trusted key entry. `public_key` is the base64 32-byte ed25519 key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TrustedKey {
    #[serde(rename = "publicKey", alias = "public_key")]
    pub public_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, rename = "addedAt", alias = "added_at", skip_serializing_if = "String::is_empty")]
    pub added_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct TrustFile {
    keys: Vec<TrustedKey>,
}

/// Trusted-key store persisted to a JSON file.
pub struct TrustStore {
    path: PathBuf,
    keys: Vec<TrustedKey>,
}

impl TrustStore {
    /// Load from the default path (`~/.starriver/trusted-keys.json`).
    pub fn load() -> Self {
        Self::with_path(crate::plugin::home_dir().join(".starriver").join("trusted-keys.json"))
    }

    /// Load from an explicit path (tests / migration). Missing/corrupt → empty.
    pub fn with_path(path: PathBuf) -> Self {
        let keys = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<TrustFile>(&text).ok())
            .map(|f| f.keys)
            .unwrap_or_default();
        Self { path, keys }
    }

    fn save(&self) -> anyhow::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&TrustFile { keys: self.keys.clone() })?;
        std::fs::write(&self.path, json)?;
        Ok(())
    }

    pub fn list(&self) -> &[TrustedKey] {
        &self.keys
    }

    /// The base64 public keys (for signature assessment).
    pub fn public_keys(&self) -> Vec<String> {
        self.keys.iter().map(|k| k.public_key.clone()).collect()
    }

    pub fn contains(&self, public_key: &str) -> bool {
        match crate::plugin_sign::decode_public_key(public_key) {
            Ok(target) => self
                .keys
                .iter()
                .any(|k| crate::plugin_sign::decode_public_key(&k.public_key).map(|b| b == target).unwrap_or(false)),
            Err(_) => false,
        }
    }

    /// Import a key (validated as a real ed25519 public key). Idempotent by key
    /// bytes — re-importing refreshes the label. Returns the updated list.
    pub fn add(&mut self, public_key: &str, label: Option<String>) -> anyhow::Result<Vec<TrustedKey>> {
        let bytes = crate::plugin_sign::decode_public_key(public_key)?;
        let normalized = base64::engine::general_purpose::STANDARD.encode(bytes);
        let added_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs().to_string())
            .unwrap_or_default();
        if let Some(existing) = self
            .keys
            .iter_mut()
            .find(|k| crate::plugin_sign::decode_public_key(&k.public_key).map(|b| b == bytes).unwrap_or(false))
        {
            existing.label = label;
        } else {
            self.keys.push(TrustedKey { public_key: normalized, label, added_at });
        }
        self.save()?;
        Ok(self.keys.clone())
    }

    /// Remove a key by its base64 public key. Returns the updated list.
    pub fn remove(&mut self, public_key: &str) -> anyhow::Result<Vec<TrustedKey>> {
        let target = crate::plugin_sign::decode_public_key(public_key).ok();
        self.keys.retain(|k| match (&target, crate::plugin_sign::decode_public_key(&k.public_key).ok()) {
            (Some(t), Some(b)) => t != &b,
            _ => k.public_key.trim() != public_key.trim(),
        });
        self.save()?;
        Ok(self.keys.clone())
    }
}

/// Default store path (for callers that only need the location).
pub fn default_path() -> PathBuf {
    crate::plugin::home_dir().join(".starriver").join("trusted-keys.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    fn key_b64(seed: u8) -> String {
        base64::engine::general_purpose::STANDARD
            .encode(SigningKey::from_bytes(&[seed; 32]).verifying_key().to_bytes())
    }

    #[test]
    fn add_remove_list_roundtrip_and_contains() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted-keys.json");
        let mut store = TrustStore::with_path(path.clone());
        assert!(store.list().is_empty());
        let k1 = key_b64(1);
        let k2 = key_b64(2);
        store.add(&k1, Some("alice".into())).unwrap();
        store.add(&k2, None).unwrap();
        assert_eq!(store.list().len(), 2);
        assert!(store.contains(&k1));
        // Reload from disk sees the same keys.
        let reloaded = TrustStore::with_path(path.clone());
        assert_eq!(reloaded.list().len(), 2);
        assert!(reloaded.contains(&k2));
        // Idempotent re-import refreshes label, no duplicate.
        store.add(&k1, Some("alice2".into())).unwrap();
        assert_eq!(store.list().len(), 2);
        assert_eq!(store.list().iter().find(|k| k.public_key == k1).unwrap().label.as_deref(), Some("alice2"));
        // Remove.
        store.remove(&k1).unwrap();
        assert!(!store.contains(&k1));
        assert!(store.contains(&k2));
        assert_eq!(TrustStore::with_path(path).list().len(), 1);
    }

    #[test]
    fn invalid_key_is_rejected_at_import() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = TrustStore::with_path(dir.path().join("t.json"));
        assert!(store.add("not-base64!!!", None).is_err());
        assert!(store.add(&base64::engine::general_purpose::STANDARD.encode([0u8; 31]), None).is_err());
        assert!(store.list().is_empty());
    }
}
