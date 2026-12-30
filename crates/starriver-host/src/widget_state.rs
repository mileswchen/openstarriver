//! WI-258: host-managed widget state facade.
//!
//! Plugin UIs run in opaque-origin sandbox iframes where `localStorage` is
//! unavailable, so the host persists their state in SQLite (`host_store`
//! `widget_state`). This facade validates identifiers, serializes values, and
//! maps store errors to typed facade errors the protocol layer turns into
//! stable wire codes. The `plugin` identity passed in is already resolved by
//! the protocol layer (bridge-overwritten `params.plugin` for the builtin shell
//! path, or the locked `plugin:<name>` caller scope) — never trust a raw frame
//! claim here.

use crate::host_store::{WidgetStateKeyInfo, WidgetStateStoreError};
use crate::HostRuntime;
use serde_json::Value;

/// Maximum character length for `key`, `surface`, and `sessionId` identifiers.
const IDENT_MAX_CHARS: usize = 256;

/// Typed facade errors so the protocol layer can map stable wire codes.
#[derive(Debug)]
pub enum WidgetStateError {
    /// Malformed identifiers (empty key, over-long surface/session/key).
    InvalidParams(String),
    /// Single value exceeds the per-value byte cap (carries the byte size).
    ValueTooLarge(usize),
    /// Per-plugin total would exceed the quota (carries projected used + limit).
    Quota { used: usize, limit: usize },
    /// Underlying host/store failure.
    Host(anyhow::Error),
}

impl std::fmt::Display for WidgetStateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidParams(m) => f.write_str(m),
            Self::ValueTooLarge(bytes) => write!(f, "value too large ({bytes} bytes)"),
            Self::Quota { used, limit } => {
                write!(f, "plugin state quota exceeded ({used}/{limit} bytes)")
            }
            Self::Host(e) => write!(f, "{e}"),
        }
    }
}

impl From<WidgetStateStoreError> for WidgetStateError {
    fn from(e: WidgetStateStoreError) -> Self {
        match e {
            WidgetStateStoreError::ValueTooLarge(b) => Self::ValueTooLarge(b),
            WidgetStateStoreError::Quota { used, limit } => Self::Quota { used, limit },
            WidgetStateStoreError::Sqlite(m) => Self::Host(anyhow::anyhow!(m)),
        }
    }
}

/// Validate the scope identifiers shared by every widget-state method. `key`
/// must be non-empty; all three are capped at [`IDENT_MAX_CHARS`] characters.
/// `surface`/`session_id` may be empty (plugin-global / tab-level).
fn validate_scope(surface: &str, session_id: &str, key: &str) -> Result<(), WidgetStateError> {
    if key.trim().is_empty() {
        return Err(WidgetStateError::InvalidParams("key must not be empty".into()));
    }
    for (name, val) in [("key", key), ("surface", surface), ("sessionId", session_id)] {
        if val.chars().count() > IDENT_MAX_CHARS {
            return Err(WidgetStateError::InvalidParams(format!(
                "{name} exceeds {IDENT_MAX_CHARS} characters"
            )));
        }
    }
    Ok(())
}

impl HostRuntime {
    /// Upsert one state value. Returns the stored byte size. Quota violations
    /// leave the prior value intact (the store checks inside one transaction).
    pub fn widget_state_set(
        &self,
        plugin: String,
        surface: String,
        session_id: String,
        key: String,
        value: Value,
    ) -> Result<usize, WidgetStateError> {
        validate_scope(&surface, &session_id, &key)?;
        let value_json = serde_json::to_string(&value)
            .map_err(|e| WidgetStateError::InvalidParams(format!("value is not serializable: {e}")))?;
        let inner = self.inner.blocking_lock();
        let inner = inner
            .as_ref()
            .ok_or_else(|| WidgetStateError::Host(anyhow::anyhow!("runtime not initialized")))?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let bytes = inner
            .host_store
            .widget_state_set(&plugin, &surface, &session_id, &key, &value_json, now)?;
        Ok(bytes)
    }

    /// Read one state value. `None` when the key is absent (protocol renders
    /// `{ value: null, updatedAt: null }`).
    pub fn widget_state_get(
        &self,
        plugin: String,
        surface: String,
        session_id: String,
        key: String,
    ) -> Result<Option<(Value, i64)>, WidgetStateError> {
        validate_scope(&surface, &session_id, &key)?;
        let inner = self.inner.blocking_lock();
        let inner = inner
            .as_ref()
            .ok_or_else(|| WidgetStateError::Host(anyhow::anyhow!("runtime not initialized")))?;
        let row = inner
            .host_store
            .widget_state_get(&plugin, &surface, &session_id, &key)?;
        match row {
            Some((json, updated_at)) => {
                let value = serde_json::from_str(&json).map_err(|e| {
                    WidgetStateError::Host(anyhow::anyhow!("stored value corrupt: {e}"))
                })?;
                Ok(Some((value, updated_at)))
            }
            None => Ok(None),
        }
    }

    /// Delete one state value (idempotent). Returns whether a row existed.
    pub fn widget_state_delete(
        &self,
        plugin: String,
        surface: String,
        session_id: String,
        key: String,
    ) -> Result<bool, WidgetStateError> {
        validate_scope(&surface, &session_id, &key)?;
        let inner = self.inner.blocking_lock();
        let inner = inner
            .as_ref()
            .ok_or_else(|| WidgetStateError::Host(anyhow::anyhow!("runtime not initialized")))?;
        Ok(inner
            .host_store
            .widget_state_delete(&plugin, &surface, &session_id, &key)?)
    }

    /// List key metadata for the plugin, optionally narrowed by surface and/or
    /// session. Never returns value payloads.
    pub fn widget_state_list(
        &self,
        plugin: String,
        surface: Option<String>,
        session_id: Option<String>,
    ) -> Result<Vec<WidgetStateKeyInfo>, WidgetStateError> {
        if let Some(s) = surface.as_deref() {
            if s.chars().count() > IDENT_MAX_CHARS {
                return Err(WidgetStateError::InvalidParams(format!(
                    "surface exceeds {IDENT_MAX_CHARS} characters"
                )));
            }
        }
        if let Some(s) = session_id.as_deref() {
            if s.chars().count() > IDENT_MAX_CHARS {
                return Err(WidgetStateError::InvalidParams(format!(
                    "sessionId exceeds {IDENT_MAX_CHARS} characters"
                )));
            }
        }
        let inner = self.inner.blocking_lock();
        let inner = inner
            .as_ref()
            .ok_or_else(|| WidgetStateError::Host(anyhow::anyhow!("runtime not initialized")))?;
        Ok(inner.host_store.widget_state_list(
            &plugin,
            surface.as_deref(),
            session_id.as_deref(),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_scope_rejects_empty_key_and_overlong_idents() {
        assert!(matches!(
            validate_scope("", "", ""),
            Err(WidgetStateError::InvalidParams(_))
        ));
        assert!(matches!(
            validate_scope("", "", "   "),
            Err(WidgetStateError::InvalidParams(_))
        ));
        assert!(validate_scope("", "", "ok").is_ok());
        assert!(validate_scope("tab", "s1", "ok").is_ok());
        let long = "x".repeat(IDENT_MAX_CHARS + 1);
        assert!(matches!(
            validate_scope("", "", &long),
            Err(WidgetStateError::InvalidParams(_))
        ));
        assert!(matches!(
            validate_scope(&long, "", "k"),
            Err(WidgetStateError::InvalidParams(_))
        ));
        assert!(matches!(
            validate_scope("", &long, "k"),
            Err(WidgetStateError::InvalidParams(_))
        ));
        // exactly the cap is allowed
        let cap = "x".repeat(IDENT_MAX_CHARS);
        assert!(validate_scope(&cap, &cap, &cap).is_ok());
    }

    #[test]
    fn store_error_maps_to_facade_error() {
        assert!(matches!(
            WidgetStateError::from(WidgetStateStoreError::ValueTooLarge(99)),
            WidgetStateError::ValueTooLarge(99)
        ));
        assert!(matches!(
            WidgetStateError::from(WidgetStateStoreError::Quota { used: 10, limit: 5 }),
            WidgetStateError::Quota { used: 10, limit: 5 }
        ));
        assert!(matches!(
            WidgetStateError::from(WidgetStateStoreError::Sqlite("boom".into())),
            WidgetStateError::Host(_)
        ));
    }

    /// WI-258 acceptance #4: uninstalling a plugin clears its widget state.
    #[test]
    fn uninstall_plugin_clears_widget_state() {
        crate::testutil::with_temp_home(|home| {
            // Minimal installable plugin: a source dir with one SKILL.md.
            let src = home.join("demo");
            std::fs::create_dir_all(src.join("s1")).unwrap();
            std::fs::write(src.join("s1").join("SKILL.md"), "---\nname: s1\n---\n\nbody\n").unwrap();
            let entry = crate::plugin::install_plugin(src.to_str().unwrap()).expect("install");
            assert_eq!(entry.name, "demo");

            let rt = HostRuntime::new(None).expect("runtime constructs");
            // Seed state for the installed plugin (and another plugin to keep).
            rt.widget_state_set("demo".into(), "".into(), "".into(), "k".into(), serde_json::json!(1))
                .expect("seed demo");
            rt.widget_state_set("keep".into(), "".into(), "".into(), "k".into(), serde_json::json!(2))
                .expect("seed keep");

            rt.uninstall_plugin("demo".into()).expect("uninstall");

            assert!(
                rt.widget_state_list("demo".into(), None, None).unwrap().is_empty(),
                "uninstalled plugin's widget state must be cleared"
            );
            assert_eq!(
                rt.widget_state_list("keep".into(), None, None).unwrap().len(),
                1,
                "other plugins' state is untouched"
            );
        });
    }
}