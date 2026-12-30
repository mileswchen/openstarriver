//! WI-264: plugin marketplaces.
//!
//! A marketplace is a git repository whose root holds `marketplace.json` — a
//! Claude Code–compatible subset:
//!
//! ```json
//! { "name": "starplugins", "description": "…",
//!   "plugins": [
//!     { "name": "starpaper", "description": "…", "source": "./starpaper" },
//!     { "name": "foo", "source": "https://github.com/org/foo.git", "sha": "0f1e2d…" }
//!   ] }
//! ```
//!
//! A plugin `source` is either a subdirectory of the marketplace repository
//! (`./sub`, how the first-party `starplugins` monorepo ships its plugins) or an
//! absolute `https://` / `git@` git URL with an optional `sha` pin. The repo is
//! shallow-cloned into `~/.starriver/marketplaces/<name>/` and KEPT (subdirectory
//! installs resolve against it); the registry of added marketplaces lives in
//! `~/.starriver/marketplaces.json`.
//!
//! Supply chain: installing a subdirectory entry clones the marketplace repo at
//! the SHA the user saw in the index (`<url>#<sha>`), so `resolved_sha` is the
//! repo HEAD and `plugins.update` keeps resolving the same subdirectory.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::plugin::{
    PluginEntry, PluginRegistry, git_clone_head, git_head_sha, home_dir, install_plugin_from,
    is_safe_relative,
};

pub const MARKETPLACE_INVALID: &str = "MARKETPLACE_INVALID";
pub const MARKETPLACE_NOT_FOUND: &str = "MARKETPLACE_NOT_FOUND";

/// A marketplace failure with a stable, routable code (mapped by the catalog).
#[derive(Debug, Clone)]
pub struct MarketplaceError {
    pub code: &'static str,
    pub message: String,
}

impl MarketplaceError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self { code: MARKETPLACE_INVALID, message: message.into() }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self { code: MARKETPLACE_NOT_FOUND, message: message.into() }
    }
}

impl std::fmt::Display for MarketplaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for MarketplaceError {}

fn invalid(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(MarketplaceError::invalid(message))
}

fn not_found(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(MarketplaceError::not_found(message))
}

/// One plugin as declared in `marketplace.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MarketplacePlugin {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// `./subdir` (relative to the marketplace repo root) or an https/git@ URL.
    pub source: String,
    #[serde(default)]
    pub version: String,
    /// Optional commit pin for absolute git sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
}

/// Parsed `marketplace.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MarketplaceIndex {
    /// Safe id (`[A-Za-z0-9._-]+`); empty → derived from the repository URL.
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub plugins: Vec<MarketplacePlugin>,
}

/// Persisted row of `~/.starriver/marketplaces.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MarketplaceRecord {
    pub name: String,
    pub source_url: String,
    /// HEAD of the index snapshot the user saw (also the install pin).
    pub resolved_sha: String,
    #[serde(default)]
    pub added_at: String,
    #[serde(default)]
    pub description: String,
    /// WI-269: epoch secs of the last index refresh (add or refresh).
    #[serde(default)]
    pub last_refresh_at: String,
}

/// Resolved form of a plugin `source`.
#[derive(Debug, Clone, PartialEq)]
pub enum MarketSource {
    Subdir(String),
    Git { url: String },
}

/// One plugin of a marketplace listing (wire shape of `plugins.marketplaceList`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplacePluginListing {
    pub name: String,
    pub description: String,
    pub source: String,
    #[serde(default)]
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    /// `subdir` (inside the marketplace repo) | `git` (absolute URL).
    pub source_kind: &'static str,
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed_sha: Option<String>,
    /// WI-269: installed but behind the index pin (entry sha or marketplace HEAD).
    #[serde(default)]
    pub update_available: bool,
}

/// One marketplace as listed (wire shape of add/remove results too).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceListing {
    pub name: String,
    pub source_url: String,
    pub resolved_sha: String,
    #[serde(default)]
    pub added_at: String,
    /// WI-269: epoch secs of the last index refresh.
    #[serde(default)]
    pub last_refresh_at: String,
    pub description: String,
    /// The cached clone (and its `marketplace.json`) is gone — add again to refresh.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub missing: bool,
    pub plugin_count: usize,
    pub plugins: Vec<MarketplacePluginListing>,
}

// ── validation (pure) ──

/// Marketplace ids name a cache directory: one plain segment, no traversal.
pub fn is_safe_marketplace_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

fn parse_source(source: &str) -> Result<MarketSource, String> {
    let s = source.trim();
    if s.is_empty() {
        return Err("source is empty".into());
    }
    if s.starts_with("https://") || s.starts_with("git@") {
        return Ok(MarketSource::Git { url: s.to_string() });
    }
    if s.contains("://") || s.starts_with('/') || s.contains('\\') || Path::new(s).is_absolute() {
        return Err(format!("source {source:?} must be a repository subdirectory (./dir) or an https:// / git@ URL"));
    }
    let rel = s.strip_prefix("./").unwrap_or(s);
    if !is_safe_relative(rel) {
        return Err(format!("source {source:?} is not a safe repository subdirectory"));
    }
    Ok(MarketSource::Subdir(rel.to_string()))
}

/// Parse + validate `marketplace.json`. A missing/empty `name` is left empty for
/// the caller to derive from the URL; everything else must be well formed or the
/// whole index is rejected (`MARKETPLACE_INVALID`) — never a partial import.
pub fn parse_index(json: &str) -> Result<MarketplaceIndex, MarketplaceError> {
    let index: MarketplaceIndex = serde_json::from_str(json)
        .map_err(|e| MarketplaceError::invalid(format!("marketplace.json is not valid: {e}")))?;
    if !index.name.is_empty() && !is_safe_marketplace_name(&index.name) {
        return Err(MarketplaceError::invalid(format!(
            "marketplace name {:?} must match [A-Za-z0-9._-]+ and not start with '.'",
            index.name
        )));
    }
    let mut seen = std::collections::BTreeSet::new();
    for p in &index.plugins {
        if p.name.trim().is_empty() {
            return Err(MarketplaceError::invalid("marketplace plugin entry without a name"));
        }
        if !seen.insert(p.name.as_str()) {
            return Err(MarketplaceError::invalid(format!("duplicate marketplace plugin name {:?}", p.name)));
        }
        parse_source(&p.source).map_err(|e| MarketplaceError::invalid(format!("marketplace plugin {:?}: {e}", p.name)))?;
        if let Some(sha) = &p.sha {
            let ok = (7..=64).contains(&sha.len()) && sha.chars().all(|c| c.is_ascii_hexdigit());
            if !ok {
                return Err(MarketplaceError::invalid(format!("marketplace plugin {:?} has a malformed sha pin", p.name)));
            }
        }
    }
    Ok(index)
}

/// The `plugins.install`-style source a marketplace entry installs from.
/// Subdirectory entries pin the marketplace repo at the index SHA the user saw.
pub fn install_source_for(entry: &MarketplacePlugin, record: &MarketplaceRecord) -> Result<(String, Option<String>), MarketplaceError> {
    match parse_source(&entry.source) {
        Err(e) => Err(MarketplaceError::invalid(format!("marketplace plugin {:?}: {e}", entry.name))),
        Ok(MarketSource::Subdir(sub)) => {
            let pinned = if record.resolved_sha.is_empty() {
                record.source_url.clone()
            } else {
                format!("{}#{}", record.source_url, record.resolved_sha)
            };
            Ok((pinned, Some(sub)))
        }
        Ok(MarketSource::Git { url }) => {
            let pinned = match &entry.sha {
                Some(sha) => format!("{url}#{sha}"),
                None => url,
            };
            Ok((pinned, None))
        }
    }
}

// ── persistence ──

fn star_dir(root: &Path) -> PathBuf {
    root.join(".starriver")
}

fn registry_path(root: &Path) -> PathBuf {
    star_dir(root).join("marketplaces.json")
}

fn cache_dir(root: &Path, name: &str) -> PathBuf {
    star_dir(root).join("marketplaces").join(name)
}

fn load_records(root: &Path) -> anyhow::Result<Vec<MarketplaceRecord>> {
    let path = registry_path(root);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = std::fs::read_to_string(&path)?;
    match serde_json::from_str(&content) {
        Ok(records) => Ok(records),
        Err(error) => {
            // Same policy as market.rs: never overwrite a corrupt registry
            // silently — keep a backup and start empty.
            let backup = path.with_extension("json.corrupt");
            let _ = std::fs::copy(&path, &backup);
            tracing::warn!(path = %path.display(), %error, backup = %backup.display(), "marketplaces.json corrupt; starting empty (backup kept)");
            Ok(Vec::new())
        }
    }
}

fn save_records(root: &Path, records: &[MarketplaceRecord]) -> anyhow::Result<()> {
    let path = registry_path(root);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(records)?)?;
    Ok(())
}

fn now_secs() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_default()
}

/// Last path segment of a git URL minus `.git` (fallback marketplace name).
fn derive_marketplace_name(url: &str) -> String {
    let cleaned = url.trim_end_matches('/');
    let seg = cleaned.rsplit(['/', ':']).next().unwrap_or("marketplace");
    let seg = seg.trim_end_matches(".git");
    if seg.is_empty() { "marketplace".to_string() } else { seg.to_string() }
}

fn read_cached_index(dir: &Path) -> Option<MarketplaceIndex> {
    let path = dir.join("marketplace.json");
    let content = std::fs::read_to_string(path).ok()?;
    parse_index(&content).ok()
}

fn listing(record: &MarketplaceRecord, index: Option<MarketplaceIndex>, plugins: &PluginRegistry) -> MarketplaceListing {
    let entries: Vec<MarketplacePlugin> = match &index {
        Some(i) => i.plugins.clone(),
        None => Vec::new(),
    };
    let listings: Vec<MarketplacePluginListing> = entries
        .iter()
        .map(|p| {
            let installed = plugins.get(&p.name);
            let installed_sha = installed.and_then(|e| e.resolved_sha.clone());
            // WI-269: the index pin the bits would lock to — entry sha (pinned
            // git) or the marketplace HEAD (subdir / unpinned). An installed
            // plugin behind that pin has an update available.
            let latest_pin = p.sha.clone().unwrap_or_else(|| record.resolved_sha.clone());
            let update_available = installed.is_some()
                && installed_sha.is_some()
                && !latest_pin.is_empty()
                && installed_sha.as_deref() != Some(latest_pin.as_str());
            MarketplacePluginListing {
                name: p.name.clone(),
                description: p.description.clone(),
                source: p.source.clone(),
                version: p.version.clone(),
                sha: p.sha.clone(),
                source_kind: match parse_source(&p.source) {
                    Ok(MarketSource::Subdir(_)) => "subdir",
                    _ => "git",
                },
                installed: installed.is_some(),
                installed_sha,
                update_available,
            }
        })
        .collect();
    MarketplaceListing {
        name: record.name.clone(),
        source_url: record.source_url.clone(),
        resolved_sha: record.resolved_sha.clone(),
        added_at: record.added_at.clone(),
        last_refresh_at: record.last_refresh_at.clone(),
        description: if record.description.is_empty() {
            index.as_ref().map(|i| i.description.clone()).unwrap_or_default()
        } else {
            record.description.clone()
        },
        missing: index.is_none(),
        plugin_count: listings.len(),
        plugins: listings,
    }
}

// ── operations (root-rooted; HOME wrappers below) ──

/// Clone the marketplace repo, validate its index, cache it under
/// `marketplaces/<name>` and upsert the record. Adding an existing name refreshes
/// it (new clone, new SHA) while keeping the original `added_at`.
pub fn marketplace_add_into(root: &Path, url: &str) -> anyhow::Result<MarketplaceListing> {
    let url = url.trim();
    if url.is_empty() {
        return Err(invalid("marketplace url is empty"));
    }
    let base = star_dir(root).join("marketplaces");
    std::fs::create_dir_all(&base)?;
    // Clone into a staging dir first; a failed add leaves nothing behind.
    let staging = base.join(format!(".staging-{}-{}", std::process::id(), now_secs()));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    let result = (|| -> anyhow::Result<(MarketplaceIndex, String, String)> {
        git_clone_head(url, &staging).map_err(|e| anyhow::anyhow!("failed to clone marketplace {url}: {e}"))?;
        let index_path = staging.join("marketplace.json");
        let content = std::fs::read_to_string(&index_path)
            .map_err(|_| invalid(format!("no marketplace.json at the repository root of {url}")))?;
        let mut index = parse_index(&content).map_err(anyhow::Error::new)?;
        if index.name.is_empty() {
            index.name = derive_marketplace_name(url);
            if !is_safe_marketplace_name(&index.name) {
                return Err(invalid(format!("cannot derive a safe marketplace name from {url}; set \"name\" in marketplace.json")));
            }
        }
        let sha = git_head_sha(&staging).unwrap_or_default();
        let name = index.name.clone();
        Ok((index, name, sha))
    })();
    let (index, name, sha) = match result {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };
    let final_dir = base.join(&name);
    if final_dir.exists() {
        std::fs::remove_dir_all(&final_dir)?;
    }
    if let Err(e) = std::fs::rename(&staging, &final_dir) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(anyhow::anyhow!("failed to move marketplace clone into place: {e}"));
    }

    let mut records = load_records(root)?;
    let record = match records.iter_mut().find(|r| r.name == name) {
        Some(existing) => {
            existing.source_url = url.to_string();
            existing.resolved_sha = sha;
            existing.description = index.description.clone();
            existing.last_refresh_at = now_secs();
            existing.clone()
        }
        None => {
            let record = MarketplaceRecord {
                name: name.clone(),
                source_url: url.to_string(),
                resolved_sha: sha,
                added_at: now_secs(),
                description: index.description.clone(),
                last_refresh_at: now_secs(),
            };
            records.push(record.clone());
            record
        }
    };
    save_records(root, &records)?;
    let plugins = PluginRegistry::with_path(star_dir(root).join("plugins.yaml"))?;
    Ok(listing(&record, Some(index), &plugins))
}

/// WI-269: re-clone a marketplace's HEAD into its cache, updating the index SHA
/// and `last_refresh_at` while keeping `added_at`/`name`/`source_url`. Fail-soft:
/// any clone/parse error before the cache swap leaves the old cache and record
/// untouched (offline refresh is a no-op the caller can ignore).
pub fn marketplace_refresh_into(root: &Path, name: &str) -> anyhow::Result<MarketplaceListing> {
    if !is_safe_marketplace_name(name) {
        return Err(not_found(format!("marketplace not found: {name}")));
    }
    let mut records = load_records(root)?;
    let record = records
        .iter()
        .find(|r| r.name == name)
        .cloned()
        .ok_or_else(|| not_found(format!("marketplace not found: {name}")))?;
    let base = star_dir(root).join("marketplaces");
    std::fs::create_dir_all(&base)?;
    let staging = base.join(format!(".staging-{}-{}", std::process::id(), now_secs()));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    let result = (|| -> anyhow::Result<(MarketplaceIndex, String)> {
        git_clone_head(&record.source_url, &staging)
            .map_err(|e| anyhow::anyhow!("failed to refresh marketplace {name}: {e}"))?;
        let content = std::fs::read_to_string(staging.join("marketplace.json"))
            .map_err(|_| invalid(format!("no marketplace.json at the repository root of {}", record.source_url)))?;
        let index = parse_index(&content).map_err(anyhow::Error::new)?;
        let sha = git_head_sha(&staging).unwrap_or_default();
        Ok((index, sha))
    })();
    let (index, sha) = match result {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };
    let final_dir = cache_dir(root, name);
    if final_dir.exists() {
        std::fs::remove_dir_all(&final_dir)?;
    }
    if let Err(e) = std::fs::rename(&staging, &final_dir) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(anyhow::anyhow!("failed to move marketplace clone into place: {e}"));
    }
    let updated = {
        let existing = records.iter_mut().find(|r| r.name == name).unwrap();
        existing.resolved_sha = sha;
        existing.description = index.description.clone();
        existing.last_refresh_at = now_secs();
        existing.clone()
    };
    save_records(root, &records)?;
    let plugins = PluginRegistry::with_path(star_dir(root).join("plugins.yaml"))?;
    Ok(listing(&updated, Some(index), &plugins))
}

/// Every added marketplace with its cached index and per-plugin installed state.
/// No network: reads the cached clones.
pub fn marketplace_list_into(root: &Path) -> anyhow::Result<Vec<MarketplaceListing>> {
    let records = load_records(root)?;
    let plugins = PluginRegistry::with_path(star_dir(root).join("plugins.yaml"))?;
    Ok(records
        .iter()
        .map(|record| {
            let index = if is_safe_marketplace_name(&record.name) {
                read_cached_index(&cache_dir(root, &record.name))
            } else {
                None
            };
            listing(record, index, &plugins)
        })
        .collect())
}

/// Drop a marketplace's record and cached clone. Installed plugins are untouched.
/// Returns the remaining marketplaces.
pub fn marketplace_remove_into(root: &Path, name: &str) -> anyhow::Result<Vec<MarketplaceListing>> {
    if !is_safe_marketplace_name(name) {
        return Err(not_found(format!("marketplace not found: {name}")));
    }
    let mut records = load_records(root)?;
    let before = records.len();
    records.retain(|r| r.name != name);
    if records.len() == before {
        return Err(not_found(format!("marketplace not found: {name}")));
    }
    save_records(root, &records)?;
    let dir = cache_dir(root, name);
    if dir.exists() {
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            tracing::warn!(dir = %dir.display(), %e, "marketplace cache left behind");
        }
    }
    marketplace_list_into(root)
}

/// Install one marketplace plugin through the regular install path. Subdirectory
/// entries clone the marketplace repo at the listed SHA; absolute entries use
/// their own URL (pinned when the index declares a `sha`).
pub fn marketplace_install_into(root: &Path, marketplace: &str, plugin: &str) -> anyhow::Result<PluginEntry> {
    if !is_safe_marketplace_name(marketplace) {
        return Err(not_found(format!("marketplace not found: {marketplace}")));
    }
    let records = load_records(root)?;
    let record = records
        .iter()
        .find(|r| r.name == marketplace)
        .cloned()
        .ok_or_else(|| not_found(format!("marketplace not found: {marketplace}")))?;
    let index = read_cached_index(&cache_dir(root, marketplace))
        .ok_or_else(|| not_found(format!("marketplace {marketplace:?} has no cached index; add it again to refresh")))?;
    let entry = index
        .plugins
        .iter()
        .find(|p| p.name == plugin)
        .cloned()
        .ok_or_else(|| not_found(format!("plugin {plugin:?} is not in marketplace {marketplace:?}")))?;
    let (source, subdir) = install_source_for(&entry, &record).map_err(anyhow::Error::new)?;
    install_plugin_from(root, &source, subdir.as_deref())
}

// ── HOME-rooted wrappers (what the HostRuntime calls) ──

pub fn marketplace_add(url: &str) -> anyhow::Result<MarketplaceListing> {
    marketplace_add_into(&home_dir(), url)
}

/// WI-269: refresh one marketplace's cached index (HEAD). See [`marketplace_refresh_into`].
pub fn marketplace_refresh(name: &str) -> anyhow::Result<MarketplaceListing> {
    marketplace_refresh_into(&home_dir(), name)
}

pub fn marketplace_list() -> anyhow::Result<Vec<MarketplaceListing>> {
    marketplace_list_into(&home_dir())
}

pub fn marketplace_remove(name: &str) -> anyhow::Result<Vec<MarketplaceListing>> {
    marketplace_remove_into(&home_dir(), name)
}

pub fn marketplace_install(marketplace: &str, plugin: &str) -> anyhow::Result<PluginEntry> {
    marketplace_install_into(&home_dir(), marketplace, plugin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git_available() -> bool {
        Command::new("git").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
    }

    /// A local git marketplace repo: `marketplace.json` at the root plus one
    /// skill per `subdir`. Returns its `file://` URL and HEAD sha.
    fn git_market_repo(dir: &Path, index: &str, subdirs: &[(&str, &str)]) -> (String, String) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("marketplace.json"), index).unwrap();
        for (sub, body) in subdirs {
            std::fs::create_dir_all(dir.join(sub).join("skill")).unwrap();
            std::fs::write(dir.join(sub).join("skill").join("SKILL.md"), format!("---\nname: skill\n---\n{body}\n")).unwrap();
        }
        commit_all(dir)
    }

    fn commit_all(dir: &Path) -> (String, String) {
        let run = |args: &[&str]| {
            let ok = Command::new("git").args(args).current_dir(dir).status().unwrap().success();
            assert!(ok, "git {args:?} failed");
        };
        run(&["init", "-q"]);
        run(&["add", "."]);
        run(&["-c", "user.name=test", "-c", "user.email=test@example.com", "commit", "-q", "-m", "snapshot"]);
        let out = Command::new("git").args(["rev-parse", "HEAD"]).current_dir(dir).output().unwrap();
        (format!("file://{}", dir.display()), String::from_utf8(out.stdout).unwrap().trim().to_string())
    }

    const INDEX: &str = r#"{
      "name": "starplugins",
      "description": "first-party plugins",
      "plugins": [
        { "name": "starpaper", "description": "Papers", "source": "./starpaper", "version": "0.1.0" },
        { "name": "remote", "description": "Remote", "source": "https://github.com/org/remote.git", "sha": "0f1e2d3c4b5a69788796a5b4c3d2e1f00112233" },
        { "name": "headonly", "source": "git@github.com:org/head.git" }
      ]
    }"#;

    #[test]
    fn parse_index_accepts_the_first_party_shape_and_resolves_sources() {
        let index = parse_index(INDEX).unwrap();
        assert_eq!(index.name, "starplugins");
        assert_eq!(index.plugins.len(), 3);
        assert_eq!(parse_source("./starpaper").unwrap(), MarketSource::Subdir("starpaper".into()));
        assert_eq!(parse_source("ui/../x").unwrap_err().contains("safe"), true);
        assert_eq!(parse_source("https://x/y.git").unwrap(), MarketSource::Git { url: "https://x/y.git".into() });
        assert_eq!(parse_source("git@h:o/r.git").unwrap(), MarketSource::Git { url: "git@h:o/r.git".into() });
        for bad in ["", "http://x/y.git", "file:///tmp/x", "/abs/x", "a//b", "./..", "C:\\x"] {
            assert!(parse_source(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn parse_index_rejects_bad_json_names_duplicates_and_pins_atomically() {
        assert_eq!(parse_index("{not json").unwrap_err().code, MARKETPLACE_INVALID);
        let bad_name = parse_index(r#"{"name":"../evil","plugins":[]}"#).unwrap_err();
        assert_eq!(bad_name.code, MARKETPLACE_INVALID);
        let dup = parse_index(r#"{"name":"m","plugins":[{"name":"a","source":"./a"},{"name":"a","source":"./b"}]}"#).unwrap_err();
        assert!(dup.message.contains("duplicate"));
        let bad_source = parse_index(r#"{"name":"m","plugins":[{"name":"a","source":"../a"}]}"#).unwrap_err();
        assert!(bad_source.message.contains("\"a\""), "{}", bad_source.message);
        let bad_sha = parse_index(r#"{"name":"m","plugins":[{"name":"a","source":"https://x/a.git","sha":"zzz"}]}"#).unwrap_err();
        assert!(bad_sha.message.contains("sha"));
        assert!(parse_index(r#"{"plugins":[{"source":"./a"}]}"#).is_err(), "nameless entry");
        // An empty name is deferred to URL derivation, not rejected.
        assert_eq!(parse_index(r#"{"plugins":[]}"#).unwrap().name, "");
    }

    #[test]
    fn install_source_pins_the_listed_sha_for_subdirs_and_honours_entry_pins() {
        let index = parse_index(INDEX).unwrap();
        let record = MarketplaceRecord {
            name: "starplugins".into(),
            source_url: "https://github.com/org/starplugins.git".into(),
            resolved_sha: "feedface".into(),
            added_at: String::new(),
            description: String::new(),
            last_refresh_at: String::new(),
        };
        let find = |n: &str| index.plugins.iter().find(|p| p.name == n).unwrap();
        assert_eq!(
            install_source_for(find("starpaper"), &record).unwrap(),
            ("https://github.com/org/starplugins.git#feedface".to_string(), Some("starpaper".into()))
        );
        assert_eq!(
            install_source_for(find("remote"), &record).unwrap(),
            ("https://github.com/org/remote.git#0f1e2d3c4b5a69788796a5b4c3d2e1f00112233".to_string(), None)
        );
        assert_eq!(
            install_source_for(find("headonly"), &record).unwrap(),
            ("git@github.com:org/head.git".to_string(), None)
        );
        let unpinned = MarketplaceRecord { resolved_sha: String::new(), ..record.clone() };
        assert_eq!(install_source_for(find("starpaper"), &unpinned).unwrap().0, record.source_url);
    }

    #[test]
    fn marketplace_name_guards_the_cache_directory() {
        for ok in ["starplugins", "org.market_1-x", "a"] {
            assert!(is_safe_marketplace_name(ok), "{ok}");
        }
        for bad in ["", ".hidden", "..", ".", "a/b", "a\\b", "a b", "名字", &"x".repeat(65)] {
            assert!(!is_safe_marketplace_name(bad), "{bad:?}");
        }
        assert_eq!(derive_marketplace_name("https://github.com/org/starplugins.git/"), "starplugins");
        assert_eq!(derive_marketplace_name("git@github.com:org/plugins.git"), "plugins");
    }

    #[test]
    fn add_locks_head_sha_persists_and_caches() {
        if !git_available() { return; }
        let root = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let (url, sha) = git_market_repo(repo.path(), INDEX, &[("starpaper", "v1")]);

        let listing = marketplace_add_into(root.path(), &url).unwrap();
        assert_eq!(listing.name, "starplugins");
        assert_eq!(listing.resolved_sha, sha);
        assert_eq!(listing.description, "first-party plugins");
        assert_eq!(listing.plugin_count, 3);
        assert!(!listing.missing);
        let kinds: Vec<_> = listing.plugins.iter().map(|p| (p.name.as_str(), p.source_kind, p.installed)).collect();
        assert_eq!(kinds[0], ("starpaper", "subdir", false));
        assert_eq!(kinds[1], ("remote", "git", false));
        // Record + cached clone.
        let records = load_records(root.path()).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].source_url, url);
        assert!(root.path().join(".starriver/marketplaces/starplugins/marketplace.json").exists());
        assert!(root.path().join(".starriver/marketplaces/starplugins/starpaper/skill/SKILL.md").exists());
        // No staging residue.
        let staging: Vec<_> = std::fs::read_dir(root.path().join(".starriver/marketplaces")).unwrap()
            .flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with(".staging")).collect();
        assert!(staging.is_empty(), "{staging:?}");

        // Listing is offline (reads the cache) and matches.
        let listed = marketplace_list_into(root.path()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].resolved_sha, sha);
    }

    #[test]
    fn re_adding_the_same_marketplace_refreshes_the_snapshot() {
        if !git_available() { return; }
        let root = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let (url, sha1) = git_market_repo(repo.path(), INDEX, &[("starpaper", "v1")]);
        marketplace_add_into(root.path(), &url).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        // Upstream moves: description + plugin bits change.
        std::fs::write(repo.path().join("marketplace.json"), INDEX.replace("first-party plugins", "second-party plugins")).unwrap();
        std::fs::write(repo.path().join("starpaper/skill/SKILL.md"), "---\nname: skill\n---\nv2\n").unwrap();
        let (_, sha2) = commit_all(repo.path());
        let refreshed = marketplace_add_into(root.path(), &url).unwrap();
        assert_ne!(sha1, sha2);
        assert_eq!(refreshed.resolved_sha, sha2);
        assert_eq!(refreshed.description, "second-party plugins");
        let records = load_records(root.path()).unwrap();
        assert_eq!(records.len(), 1, "same name upserts, never duplicates");
        assert_eq!(records[0].added_at, refreshed.added_at, "refresh keeps the original added_at");
        // The cache was replaced, not merged.
        assert!(std::fs::read_to_string(root.path().join(".starriver/marketplaces/starplugins/marketplace.json"))
            .unwrap().contains("second-party"));
    }

    #[test]
    fn add_rejects_missing_or_invalid_index_without_residue() {
        if !git_available() { return; }
        let root = tempfile::tempdir().unwrap();
        // Repo without marketplace.json.
        let bare = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(bare.path().join("x")).unwrap();
        std::fs::write(bare.path().join("x/README.md"), "x").unwrap();
        let (url, _) = commit_all(bare.path());
        let err = marketplace_add_into(root.path(), &url).unwrap_err();
        assert_eq!(err.downcast_ref::<MarketplaceError>().unwrap().code, MARKETPLACE_INVALID);
        assert!(err.to_string().contains("no marketplace.json"), "{err}");
        assert!(load_records(root.path()).unwrap().is_empty());
        assert!(std::fs::read_dir(root.path().join(".starriver/marketplaces")).unwrap().next().is_none(), "no clone left behind");

        // Index with a traversal source.
        let bad = tempfile::tempdir().unwrap();
        let (url, _) = git_market_repo(bad.path(), r#"{"name":"m","plugins":[{"name":"a","source":"../../etc"}]}"#, &[]);
        let err = marketplace_add_into(root.path(), &url).unwrap_err();
        assert_eq!(err.downcast_ref::<MarketplaceError>().unwrap().code, MARKETPLACE_INVALID);
        assert!(load_records(root.path()).unwrap().is_empty());
        assert!(std::fs::read_dir(root.path().join(".starriver/marketplaces")).unwrap().next().is_none());

        // Unreachable URL: git error passes through as a plain failure, nothing recorded.
        let err = marketplace_add_into(root.path(), "file:///nonexistent/nowhere.git").unwrap_err();
        assert!(err.downcast_ref::<MarketplaceError>().is_none(), "{err}");
        assert!(load_records(root.path()).unwrap().is_empty());
        assert!(marketplace_add_into(root.path(), "  ").unwrap_err().downcast_ref::<MarketplaceError>().unwrap().code == MARKETPLACE_INVALID);
    }

    #[test]
    fn nameless_index_derives_a_safe_name_from_the_url() {
        if !git_available() { return; }
        let root = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        // A named directory: the URL's last segment becomes the marketplace id.
        let named = repo.path().join("starplugins");
        let (url, _) = git_market_repo(&named, r#"{"plugins":[]}"#, &[]);
        let listing = marketplace_add_into(root.path(), &url).unwrap();
        assert_eq!(listing.name, "starplugins");
        assert!(root.path().join(".starriver/marketplaces/starplugins/marketplace.json").exists());
        // A last segment that is not a safe id (here: the hidden tempdir itself)
        // requires an explicit "name" — never a guessed, colliding fallback.
        let (dot_url, _) = git_market_repo(repo.path(), r#"{"plugins":[]}"#, &[]);
        let err = marketplace_add_into(root.path(), &dot_url).unwrap_err();
        assert_eq!(err.downcast_ref::<MarketplaceError>().unwrap().code, MARKETPLACE_INVALID);
        assert!(err.to_string().contains("\"name\""), "{err}");
    }

    #[test]
    fn subdirectory_entry_installs_sha_locked_and_updates_from_the_subdir() {
        if !git_available() { return; }
        crate::testutil::with_temp_home(|home| {
            let repo = tempfile::tempdir().unwrap();
            let (url, sha1) = git_market_repo(repo.path(), INDEX, &[("starpaper", "v1")]);
            let listing = marketplace_add_into(home, &url).unwrap();
            assert!(listing.plugins[0].installed == false);

            let entry = marketplace_install_into(home, "starplugins", "starpaper").unwrap();
            assert_eq!(entry.name, "starpaper");
            assert_eq!(entry.resolved_sha.as_deref(), Some(sha1.as_str()), "locked to the listed SHA");
            assert_eq!(entry.source_url, url, "pin stripped off the recorded source");
            assert_eq!(entry.source_subdir.as_deref(), Some("starpaper"));
            let skill = home.join(".starriver/skills/starpaper-skill/SKILL.md");
            assert!(skill.exists(), "skill directory copied under the plugin prefix");
            assert!(std::fs::read_to_string(&skill).unwrap().contains("v1"));

            // Listed as installed with its sha.
            let listed = marketplace_list_into(home).unwrap();
            assert_eq!((listed[0].plugins[0].installed, listed[0].plugins[0].installed_sha.as_deref()), (true, Some(sha1.as_str())));

            // plugins.update re-clones the marketplace repo and resolves the subdir.
            std::fs::write(repo.path().join("starpaper/skill/SKILL.md"), "---\nname: skill\n---\nv2\n").unwrap();
            let (_, sha2) = commit_all(repo.path());
            let preview = crate::plugin::update_plugin("starpaper", true).unwrap();
            assert_eq!(preview.new_sha.as_deref(), Some(sha2.as_str()));
            assert_eq!(preview.old_sha.as_deref(), Some(sha1.as_str()));
            assert!(preview.changes.iter().any(|c| c.path.contains("SKILL.md") && c.kind == "modified"), "{:?}", preview.changes);
            let applied = crate::plugin::update_plugin("starpaper", false).unwrap();
            assert_eq!(applied.entry.resolved_sha.as_deref(), Some(sha2.as_str()));
            assert_eq!(applied.entry.source_subdir.as_deref(), Some("starpaper"));
            assert!(std::fs::read_to_string(&skill).unwrap().contains("v2"));

            // Unknown marketplace / plugin → NOT_FOUND.
            assert_eq!(marketplace_install_into(home, "ghost", "starpaper").unwrap_err().downcast_ref::<MarketplaceError>().unwrap().code, MARKETPLACE_NOT_FOUND);
            assert_eq!(marketplace_install_into(home, "starplugins", "ghost").unwrap_err().downcast_ref::<MarketplaceError>().unwrap().code, MARKETPLACE_NOT_FOUND);
            assert_eq!(marketplace_install_into(home, "../x", "starpaper").unwrap_err().downcast_ref::<MarketplaceError>().unwrap().code, MARKETPLACE_NOT_FOUND);
        });
    }

    #[test]
    fn missing_cache_is_flagged_and_remove_keeps_installed_plugins() {
        if !git_available() { return; }
        let root = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let (url, _) = git_market_repo(repo.path(), INDEX, &[("starpaper", "v1")]);
        marketplace_add_into(root.path(), &url).unwrap();
        marketplace_install_into(root.path(), "starplugins", "starpaper").unwrap();

        // Cache wiped externally → flagged, installs refuse, plugins still installed.
        std::fs::remove_dir_all(root.path().join(".starriver/marketplaces/starplugins")).unwrap();
        let listed = marketplace_list_into(root.path()).unwrap();
        assert!(listed[0].missing);
        assert_eq!(listed[0].plugin_count, 0);
        let err = marketplace_install_into(root.path(), "starplugins", "starpaper").unwrap_err();
        assert_eq!(err.downcast_ref::<MarketplaceError>().unwrap().code, MARKETPLACE_NOT_FOUND);
        assert!(err.to_string().contains("add it again"));

        // Re-adding restores the cache and the listing is whole again.
        marketplace_add_into(root.path(), &url).unwrap();
        assert!(!marketplace_list_into(root.path()).unwrap()[0].missing);

        // Remove: record + cache gone; the installed plugin and its files stay.
        let remaining = marketplace_remove_into(root.path(), "starplugins").unwrap();
        assert!(remaining.is_empty());
        assert!(load_records(root.path()).unwrap().is_empty());
        assert!(!root.path().join(".starriver/marketplaces/starplugins").exists());
        let reg = PluginRegistry::with_path(root.path().join(".starriver/plugins.yaml")).unwrap();
        assert_eq!(reg.get("starpaper").unwrap().resolved_sha.as_deref().is_some(), true);
        assert!(root.path().join(".starriver/skills/starpaper-skill/SKILL.md").exists());
        assert_eq!(marketplace_remove_into(root.path(), "starplugins").unwrap_err().downcast_ref::<MarketplaceError>().unwrap().code, MARKETPLACE_NOT_FOUND);
        assert_eq!(marketplace_remove_into(root.path(), "../x").unwrap_err().downcast_ref::<MarketplaceError>().unwrap().code, MARKETPLACE_NOT_FOUND);
    }

    #[test]
    fn corrupt_registry_backs_up_and_starts_empty() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(".starriver/marketplaces.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{not json").unwrap();
        assert!(load_records(root.path()).unwrap().is_empty());
        assert!(path.with_extension("json.corrupt").exists(), "backup kept");
        // A missing file is just empty.
        std::fs::remove_file(&path).unwrap();
        assert!(load_records(root.path()).unwrap().is_empty());
    }

    #[test]
    fn serde_shapes_round_trip() {
        let index: MarketplaceIndex = serde_json::from_str(INDEX).unwrap();
        assert_eq!(serde_json::to_string(&index.plugins[0]).unwrap(), r#"{"name":"starpaper","description":"Papers","source":"./starpaper","version":"0.1.0"}"#);
        let record = MarketplaceRecord { name: "m".into(), source_url: "u".into(), resolved_sha: "s".into(), added_at: String::new(), description: String::new(), last_refresh_at: String::new() };
        let round: MarketplaceRecord = serde_json::from_str(&serde_json::to_string(&record).unwrap()).unwrap();
        assert_eq!(round, record);
        let l = listing(&record, Some(index), &PluginRegistry::with_path(tempfile::tempdir().unwrap().path().join("nope.yaml")).unwrap());
        let json = serde_json::to_value(&l).unwrap();
        assert!(json.get("missing").is_none(), "false is omitted, not sent as null");
        assert_eq!(json["plugins"][0]["sourceKind"], "subdir", "wire shape is camelCase");
        assert!(json["plugins"][0].get("installedSha").is_none(), "None fields are omitted, not null");
        assert_eq!(json["resolvedSha"], "s");
        let gone = listing(&record, None, &PluginRegistry::with_path(tempfile::tempdir().unwrap().path().join("nope.yaml")).unwrap());
        assert_eq!(serde_json::to_value(&gone).unwrap()["missing"], serde_json::Value::Bool(true));
        assert_eq!(serde_json::to_value(&gone).unwrap()["pluginCount"], 0);
    }

    /// Contract test against the first-party marketplace index when the plugin
    /// repo is on this machine (skips elsewhere): the shipped `marketplace.json`
    /// must parse atomically and every entry must resolve to a subdirectory
    /// source that pins to the listed SHA.
    #[test]
    fn first_party_marketplace_index_parses_when_present() {
        let Ok(path) = std::env::var("STARPLUGINS_MARKETPLACE_JSON") else { return; };
        let index = parse_index(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(index.name, "starplugins");
        let names: Vec<&str> = index.plugins.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"starpaper") && names.contains(&"videocut") && names.contains(&"xhs-seeding"), "{names:?}");
        let record = MarketplaceRecord {
            name: "starplugins".into(),
            source_url: "https://example.com/org/starplugins.git".into(),
            resolved_sha: "0f1e2d3c4b5a69788796a5b4c3d2e1f00112233".into(),
            added_at: String::new(),
            description: String::new(),
            last_refresh_at: String::new(),
        };
        for p in &index.plugins {
            let (source, subdir) = install_source_for(p, &record).unwrap();
            assert_eq!(subdir.as_deref(), Some(p.name.as_str()), "{}", p.name);
            assert_eq!(source, format!("{}#{}", record.source_url, record.resolved_sha));
        }
    }

    /// WI-269: update_available compares the installed resolvedSha to the index
    /// pin (subdir → marketplace HEAD); not-installed and up-to-date are false.
    #[test]
    fn update_available_compares_installed_sha_to_index_pin() {
        let root = tempfile::tempdir().unwrap();
        let mut reg = PluginRegistry::with_path(root.path().join("plugins.yaml")).unwrap();
        let index = parse_index(INDEX).unwrap();
        let record = MarketplaceRecord {
            name: "starplugins".into(),
            source_url: "https://github.com/org/starplugins.git".into(),
            resolved_sha: "feedface".into(),
            added_at: String::new(),
            description: String::new(),
            last_refresh_at: String::new(),
        };
        let entry = |sha: &str| PluginEntry {
            name: "starpaper".into(),
            description: String::new(),
            version: String::new(),
            skills: vec![],
            ui: None,
            source_url: "x".into(),
            resolved_sha: Some(sha.into()),
            source_subdir: None,
            installed_at: String::new(),
            signature_status: None,
            content_fingerprint: None,
        };
        let flag = |reg: &PluginRegistry| {
            listing(&record, Some(index.clone()), reg)
                .plugins.iter().find(|p| p.name == "starpaper").unwrap().update_available
        };
        assert!(!flag(&reg), "not installed → no update");
        reg.add(entry("feedface")).unwrap();
        assert!(!flag(&reg), "installed at HEAD → no update");
        reg.remove("starpaper").unwrap();
        reg.add(entry("oldersha")).unwrap();
        assert!(flag(&reg), "installed behind HEAD → update available");
    }

    /// WI-269: refresh re-clones HEAD, advancing resolved_sha + last_refresh_at
    /// while keeping added_at, and replaces the cached index.
    #[test]
    fn refresh_updates_sha_and_last_refresh_at_keeps_added_at() {
        if !git_available() { return; }
        let root = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let (url, sha1) = git_market_repo(repo.path(), INDEX, &[("starpaper", "v1")]);
        let added = marketplace_add_into(root.path(), &url).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(repo.path().join("marketplace.json"), INDEX.replace("first-party plugins", "second-party plugins")).unwrap();
        let (_, sha2) = commit_all(repo.path());
        let refreshed = marketplace_refresh_into(root.path(), "starplugins").unwrap();
        assert_ne!(sha1, sha2);
        assert_eq!(refreshed.resolved_sha, sha2);
        assert_eq!(refreshed.added_at, added.added_at, "refresh keeps added_at");
        assert_ne!(refreshed.last_refresh_at, added.last_refresh_at, "refresh stamps last_refresh_at");
        assert!(std::fs::read_to_string(root.path().join(".starriver/marketplaces/starplugins/marketplace.json"))
            .unwrap().contains("second-party"));
        let records = load_records(root.path()).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].last_refresh_at, refreshed.last_refresh_at);
    }

    /// WI-269: a failed refresh (source gone / offline) keeps the old cache and
    /// record intact — the caller can ignore the error and show stale data.
    #[test]
    fn refresh_failure_keeps_old_cache() {
        if !git_available() { return; }
        let root = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let (url, sha1) = git_market_repo(repo.path(), INDEX, &[("starpaper", "v1")]);
        marketplace_add_into(root.path(), &url).unwrap();
        std::fs::remove_dir_all(repo.path()).unwrap();
        assert!(marketplace_refresh_into(root.path(), "starplugins").is_err());
        let listed = marketplace_list_into(root.path()).unwrap();
        assert_eq!(listed[0].resolved_sha, sha1, "old SHA preserved");
        assert!(!listed[0].missing, "old cache still readable");
        assert!(root.path().join(".starriver/marketplaces/starplugins/marketplace.json").exists());
    }

    /// WI-269: refreshing an unknown marketplace is a not-found error.
    #[test]
    fn refresh_unknown_marketplace_is_not_found() {
        let root = tempfile::tempdir().unwrap();
        let err = marketplace_refresh_into(root.path(), "nope").unwrap_err();
        assert!(err.downcast_ref::<MarketplaceError>().map(|e| e.code == MARKETPLACE_NOT_FOUND).unwrap_or(false), "{err}");
    }
}
