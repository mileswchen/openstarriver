// Plugin registry + install/uninstall file operations.
//
// A Plugin is a bundle of one or more skills (SKILL.md files) installed from a
// local directory or a git URL. Its skills are copied into ~/.starriver/skills/
// with a "<plugin>-<skill>" prefix so they are discovered by the SkillManager.
// Installed plugins are tracked in ~/.starriver/plugins.yaml.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

/// Metadata for one installed plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginEntry {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub skills: Vec<String>,
    /// FPM P3: frontend UI contribution (tabs/permissions/theme); None for pure-skill plugins without UI.
    #[serde(default)]
    pub ui: Option<PluginUiEntry>,
    #[serde(default)]
    pub source_url: String,
    /// WI-261: the git commit the installed bits were resolved to (supply-chain
    /// audit + deterministic reinstall). None for local-directory sources and
    /// for entries written before WI-261 (serde default keeps old yaml loading).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_sha: Option<String>,
    /// WI-264: when `source_url` is a git repo and the plugin lives in a
    /// subdirectory of it (marketplace monorepo entry, `./starpaper`), the
    /// subdir relative to the repo root. Install/update resolve `<repo>/<subdir>`
    /// while `resolved_sha` stays the REPO head. None for whole-repo or
    /// local-directory sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_subdir: Option<String>,
    #[serde(default)]
    pub installed_at: String,
    /// WI-268: manifest signature status (unsigned / signed-trusted /
    /// signed-untrusted). None for entries written before WI-268.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_status: Option<String>,
    /// WI-270: deterministic content fingerprint for local (non-git) sources;
    /// None for git sources (which use resolved_sha).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_fingerprint: Option<String>,
}

/// Plugin UI manifest (`ui/manifest.json`, P3). `entry`/`theme` are paths relative to `ui/`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PluginUiEntry {
    /// Entry HTML, e.g. `index.html` (the iframe loads `starriver-plugin://<name>/ui/<entry>`).
    pub entry: String,
    pub tabs: Vec<PluginUiTab>,
    /// Declared permission whitelist (`starriver-protocol` permission constant strings).
    #[serde(default)]
    pub permissions: Vec<String>,
    /// Optional theme CSS file path (e.g. `theme.css`); its content is delivered with `plugins.list`.
    #[serde(default)]
    pub theme: Option<String>,
    /// Optional tab icon SVG file path (e.g. `icon.svg`); its content (a full
    /// `<svg>` markup string) is delivered with `plugins.list` and rendered by
    /// the sidebar at 16px with `currentColor` strokes.
    #[serde(default)]
    pub icon: Option<String>,
    /// Plugin platform P1: opt-in to spawning NEW host sessions from the UI
    /// (bare `session.execute` without a sessionId). Default false — the
    /// bridge refuses session-spawning calls unless the manifest declares
    /// this, steering data operations to `tools.call` and follow-ups to
    /// sessionId continuation. Declared background sessions are stamped
    /// `origin=plugin:<name>` and grouped apart from the user's chat.
    #[serde(default)]
    pub background: bool,
    /// Plugin platform P2: the highest permission preset this plugin's UI
    /// may request for task runs (`pluginTask.run` / `session.execute`).
    /// The bridge enforces the ceiling fail-closed: undeclared → `manual`.
    /// Order: manual < accept-edits < auto < danger-full-access. Declaring
    /// a ceiling is a manifest-level promise to the user about how much
    /// autonomy the plugin can ever ask for.
    #[serde(
        default,
        rename = "maxPermissionPreset",
        alias = "max_permission_preset",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_permission_preset: Option<String>,
    /// WI-252: egress network grant (`net.allow`). The plugin frame's CSP
    /// keeps `connect-src 'none'`; this grant is the authority for the one
    /// sanctioned channel out, `pluginTask.proxyFetch` (host-process forward,
    /// no LLM). Absent or empty ⇒ every URL is refused (fail closed). The
    /// manifest `permissions` list must ALSO carry `plugin:net` for the
    /// bridge method to pass the frame-level gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net: Option<PluginNetEntry>,
    /// WI-255: local engine declaration. The plugin ships a loopback engine
    /// (e.g. videocut's 127.0.0.1:8765) that the public-https `proxyFetch`
    /// channel can never reach (private addresses are blocked by design).
    /// This declaration is the authority for the SECOND sanctioned channel:
    /// the Electron main process reverse-proxies `starriver-engine://<plugin>/…`
    /// to exactly `127.0.0.1:<port>` (Range/streaming passthrough for video),
    /// and only such plugins get `connect-src/img-src/media-src` opened in
    /// their frame CSP. Absent ⇒ no engine channel, CSP byte-identical to legacy.
    #[serde(
        default,
        rename = "localEngine",
        alias = "local_engine",
        skip_serializing_if = "Option::is_none"
    )]
    pub local_engine: Option<LocalEngineEntry>,
    /// WI-268: optional ed25519 signature over the canonical manifest body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<crate::plugin_sign::ManifestSignature>,
}

/// WI-252: authorized outbound URL patterns. https-only; a trailing `*`
/// matches any path suffix, otherwise the path matches exactly (query
/// strings are stripped before matching). Port defaults to 443 and must be
/// written explicitly for any other value — a wildcard port is rejected at
/// install time.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PluginNetEntry {
    #[serde(default)]
    pub allow: Vec<String>,
}

impl PluginNetEntry {
    /// Install-time validation: every pattern must parse and stay inside the
    /// safety envelope (https, explicit-or-default port, no wildcard port,
    /// non-empty host). Bad patterns fail the INSTALL, not the first fetch.
    pub fn validate(&self) -> anyhow::Result<()> {
        for pattern in &self.allow {
            crate::plugin_net::parse_net_allow(pattern)
                .map_err(|e| anyhow::anyhow!("invalid net.allow entry `{pattern}`: {e}"))?;
        }
        Ok(())
    }
}

/// WI-255: the plugin's loopback engine endpoint. The host never connects to
/// anything but `127.0.0.1:<port>` — the URL inside the plugin frame carries
/// only path/query, so a frame cannot aim the proxy at another host or port.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LocalEngineEntry {
    /// Loopback port the engine listens on. Unprivileged range only
    /// (1024..=65535) — a plugin cannot claim a system service port.
    pub port: u16,
    /// Optional health probe path (must start with `/`), used by
    /// `pluginEngine.status` (S2) and install-time sanity.
    #[serde(
        default,
        rename = "healthPath",
        alias = "health_path",
        skip_serializing_if = "Option::is_none"
    )]
    pub health_path: Option<String>,
    /// Optional command the host may run (through the approval pipeline) to
    /// start the engine (`pluginEngine.start`, S2). Never auto-executed.
    #[serde(
        default,
        rename = "startCommand",
        alias = "start_command",
        skip_serializing_if = "Option::is_none"
    )]
    pub start_command: Option<String>,
}

impl LocalEngineEntry {
    /// Install-time validation, same fail-at-install contract as net.allow.
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.port < 1024 {
            anyhow::bail!("localEngine.port must be in 1024..=65535 (got {})", self.port);
        }
        if let Some(path) = &self.health_path {
            if !path.starts_with('/') {
                anyhow::bail!("localEngine.healthPath must start with `/` (got `{path}`)");
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PluginUiTab {
    pub id: String,
    pub title: String,
    /// Optional per-language titles (`{"en": "...", "zh": "..."}`) — the plugin's
    /// own i18n for the shell sidebar. Preferred over the host-dictionary
    /// fallback (`pluginTabs.<plugin>.<tabId>` in en.json/zh.json) and over the
    /// raw `title`; missing languages degrade through that same chain.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub titles: BTreeMap<String, String>,
}

/// Registry persisted to ~/.starriver/plugins.yaml (mirrors ProviderRegistry pattern).
pub struct PluginRegistry {
    plugins: Vec<PluginEntry>,
    config_path: PathBuf,
}

impl PluginRegistry {
    pub fn new() -> anyhow::Result<Self> {
        Self::with_path(Self::default_path())
    }

    /// Construct a registry rooted at an arbitrary config path (used by tests).
    pub fn with_path(config_path: PathBuf) -> anyhow::Result<Self> {
        let plugins = if config_path.exists() {
            let content = std::fs::read_to_string(&config_path).unwrap_or_default();
            serde_yaml::from_str(&content).unwrap_or_default()
        } else {
            Vec::new()
        };
        Ok(Self {
            plugins,
            config_path,
        })
    }

    fn default_path() -> PathBuf {
        home_dir().join(".starriver").join("plugins.yaml")
    }

    pub fn list(&self) -> &[PluginEntry] {
        &self.plugins
    }

    pub fn get(&self, name: &str) -> Option<&PluginEntry> {
        self.plugins.iter().find(|p| p.name == name)
    }

    pub fn add(&mut self, entry: PluginEntry) -> anyhow::Result<()> {
        self.plugins.retain(|p| p.name != entry.name);
        self.plugins.push(entry);
        self.save()
    }

    pub fn remove(&mut self, name: &str) -> anyhow::Result<()> {
        self.plugins.retain(|p| p.name != name);
        self.save()
    }

    fn save(&self) -> anyhow::Result<()> {
        if let Some(parent) = self.config_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let yaml = serde_yaml::to_string(&self.plugins)?;
        std::fs::write(&self.config_path, yaml)?;
        Ok(())
    }
}

pub(crate) fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

/// Recursively find all SKILL.md files under a directory.
fn find_skill_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(find_skill_files(&p));
            } else if p.file_name().map(|n| n == "SKILL.md").unwrap_or(false) {
                out.push(p);
            }
        }
    }
    out
}

/// Best-effort extraction of a frontmatter `name:` value from a markdown file.
fn frontmatter_name(path: &Path) -> Option<String> {
    let content = std::fs::read_to_string(path).ok()?;
    let fm = content.strip_prefix("---\n")?.split_once("\n---")?.0;
    for line in fm.lines() {
        if let Some(v) = line.strip_prefix("name:") {
            return Some(v.trim().trim_matches('"').to_string());
        }
    }
    None
}

/// Skill name from its SKILL.md (frontmatter) or the containing directory name.
fn skill_name_from_file(path: &Path) -> String {
    frontmatter_name(path)
        .or_else(|| {
            path.parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().to_string())
        })
        .unwrap_or_else(|| "skill".to_string())
}

/// Plugin name from PLUGIN.md frontmatter or the directory name.
fn plugin_name_from_dir(dir: &Path) -> String {
    let plugin_md = dir.join("PLUGIN.md");
    if plugin_md.exists() {
        if let Some(n) = frontmatter_name(&plugin_md) {
            return n;
        }
    }
    dir.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "plugin".to_string())
}

/// Derive a safe plugin name from a git URL (last path segment, minus .git).
fn derive_plugin_name(source: &str) -> String {
    let cleaned = source.trim_end_matches('/');
    let seg = cleaned.rsplit(['/', ':']).next().unwrap_or("plugin");
    seg.trim_end_matches(".git").to_string()
}

/// Install a plugin from a local directory or a git URL into the user's HOME-based
/// skill/plugin dirs. See [`install_plugin_into`].
pub fn install_plugin(source: &str) -> anyhow::Result<PluginEntry> {
    install_plugin_into(&home_dir(), source)
}

/// WI-264: like [`install_plugin_into`] but the plugin is the `subdir` of the
/// source (git repo root → `<repo>/<subdir>`); the entry records `source_subdir`
/// so `update_plugin` keeps resolving the same subdirectory. `None` = whole source.
pub fn install_plugin_from(root: &Path, source: &str, subdir: Option<&str>) -> anyhow::Result<PluginEntry> {
    if let Some(s) = subdir {
        if !is_safe_relative(s) {
            anyhow::bail!("unsafe plugin source subdir: {s:?}");
        }
    }
    install_plugin_inner(root, source, subdir, false)
}

/// WI-268: resolve + assess a source WITHOUT installing (install preview / dry-run).
/// Returns a synthetic entry carrying the signature status; nothing is written.
pub fn preview_plugin(source: &str) -> anyhow::Result<PluginEntry> {
    preview_plugin_from(&home_dir(), source, None)
}

/// Rooted variant of [`preview_plugin`] (tests / marketplace subdir sources).
pub fn preview_plugin_from(root: &Path, source: &str, subdir: Option<&str>) -> anyhow::Result<PluginEntry> {
    if let Some(s) = subdir {
        if !is_safe_relative(s) {
            anyhow::bail!("unsafe plugin source subdir: {s:?}");
        }
    }
    install_plugin_inner(root, source, subdir, true)
}

/// WI-261: split a trailing `#<sha>` pin off a git source. Local directory
/// sources are never pin-split (a `#` in a path is just a path character).
fn split_pin(source: &str) -> (&str, Option<&str>) {
    if Path::new(source).is_dir() {
        return (source, None);
    }
    match source.rsplit_once('#') {
        Some((url, sha)) if !sha.is_empty() && sha.chars().all(|c| c.is_ascii_hexdigit()) => {
            (url, Some(sha))
        }
        _ => (source, None),
    }
}

/// WI-261: shallow-clone the source HEAD into `staging` (first install path).
pub(crate) fn git_clone_head(url: &str, staging: &Path) -> anyhow::Result<()> {
    let ok = Command::new("git")
        .args(["clone", "--depth", "1", url, staging.to_str().unwrap_or("")])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        anyhow::bail!("failed to clone plugin source: {url}");
    }
    Ok(())
}

/// WI-261: materialize an exact commit into `staging`. Tries a shallow
/// fetch-by-SHA first (supported by GitHub/GitLab); servers that refuse it get
/// a full clone + checkout fallback. A SHA that exists nowhere fails the
/// install — never a silent fallback to HEAD.
fn git_fetch_sha(url: &str, sha: &str, staging: &Path) -> anyhow::Result<()> {
    let staging_str = staging.to_str().unwrap_or("");
    let init_ok = Command::new("git")
        .args(["init", "-q", staging_str])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if init_ok {
        let fetch_ok = Command::new("git")
            .args(["-C", staging_str, "fetch", "--depth", "1", "-q", url, sha])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if fetch_ok {
            let checkout_ok = Command::new("git")
                .args(["-C", staging_str, "checkout", "-q", "FETCH_HEAD"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if checkout_ok {
                return Ok(());
            }
        }
        // Fall through to the full-clone fallback with a clean staging dir.
        let _ = std::fs::remove_dir_all(staging);
    }
    let clone_ok = Command::new("git")
        .args(["clone", "-q", url, staging_str])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !clone_ok {
        anyhow::bail!("failed to clone plugin source: {url}");
    }
    let checkout_ok = Command::new("git")
        .args(["-C", staging_str, "checkout", "-q", sha])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !checkout_ok {
        anyhow::bail!("pinned commit not found in {url}: {sha}");
    }
    Ok(())
}

/// WI-261: the commit HEAD points at in a git checkout (None for local dirs).
pub(crate) fn git_head_sha(dir: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(["-C", dir.to_str()?, "rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8(out.stdout).ok()?.trim().to_string();
    if sha.is_empty() {
        None
    } else {
        Some(sha)
    }
}

/// WI-261 copy guards: a single skill directory may not exceed these bounds.
const SKILL_COPY_MAX_FILES: u64 = 4096;
const SKILL_COPY_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// WI-261: recursively copy a whole skill directory (SKILL.md + scripts/ +
/// references/ + assets/ …) verbatim. Symlinks are never followed (escape
/// guard); `.git` is excluded at every level; when the skill sits at the
/// source root, the top-level `ui/` is excluded too (UI assets travel through
/// `install_ui_assets` instead). `fs::copy` preserves permission bits, so
/// executable scripts stay executable and frontmatter unknown fields pass
/// through untouched.
fn copy_skill_dir(src: &Path, dst: &Path, is_source_root: bool) -> anyhow::Result<()> {
    let mut files: u64 = 0;
    let mut bytes: u64 = 0;
    copy_skill_dir_inner(src, dst, is_source_root, &mut files, &mut bytes)
}

fn copy_skill_dir_inner(
    src: &Path,
    dst: &Path,
    top_level: bool,
    files: &mut u64,
    bytes: &mut u64,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" {
            continue;
        }
        if top_level && name_str == "ui" {
            continue;
        }
        let path = entry.path();
        // symlink_metadata does not follow the link itself.
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let target = dst.join(&name);
        if meta.is_dir() {
            copy_skill_dir_inner(&path, &target, false, files, bytes)?;
        } else {
            *files += 1;
            *bytes += meta.len();
            if *files > SKILL_COPY_MAX_FILES || *bytes > SKILL_COPY_MAX_BYTES {
                anyhow::bail!(
                    "skill directory exceeds copy guard ({} files / {} bytes): {:?}",
                    files,
                    bytes,
                    src
                );
            }
            std::fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

/// Install a plugin rooted at `root` (used by tests to avoid touching real HOME).
/// Copies each bundled skill DIRECTORY into <root>/.starriver/skills/<plugin>-<skill>/
/// (WI-261: full directory, not just SKILL.md) and records the plugin — with the
/// resolved git SHA when the source is git — in <root>/.starriver/plugins.yaml.
fn install_plugin_into(root: &Path, source: &str) -> anyhow::Result<PluginEntry> {
    install_plugin_inner(root, source, None, false)
}

fn install_plugin_inner(root: &Path, source: &str, subdir: Option<&str>, preview_only: bool) -> anyhow::Result<PluginEntry> {
    // 1. Resolve the source directory (local path, or git into a staging dir).
    //    WI-261: `url#sha` pins an exact commit; a plain reinstall of a recorded
    //    git source reuses its locked SHA (deterministic reinstall).
    let (source_url, pin) = split_pin(source);
    let source_path = Path::new(source_url);
    let config_path = root.join(".starriver").join("plugins.yaml");
    let target_sha: Option<String> = if source_path.is_dir() {
        None
    } else {
        match pin {
            Some(sha) => Some(sha.to_string()),
            None => PluginRegistry::with_path(config_path.clone())
                .ok()
                .and_then(|reg| {
                    reg.list()
                        .iter()
                        .find(|p| p.source_url == source_url && p.resolved_sha.is_some())
                        .and_then(|p| p.resolved_sha.clone())
                }),
        }
    };
    let staging: Option<PathBuf> = if source_path.is_dir() {
        None
    } else {
        let name = derive_plugin_name(source_url);
        let staging_dir = root.join(".starriver").join("plugins-src").join(&name);
        if staging_dir.exists() {
            std::fs::remove_dir_all(&staging_dir)?;
        }
        match &target_sha {
            Some(sha) => git_fetch_sha(source_url, sha, &staging_dir)?,
            None => git_clone_head(source_url, &staging_dir)?,
        }
        Some(staging_dir)
    };
    // WI-264: the plugin may be a subdirectory of the (git) source.
    let repo_dir = staging.as_deref().unwrap_or(source_path);
    let resolved_sha = if staging.is_some() { git_head_sha(repo_dir) } else { None };
    let cleanup = || -> std::io::Result<()> {
        if let Some(st) = &staging {
            std::fs::remove_dir_all(st)?;
        }
        Ok(())
    };
    let subdir_path: Option<PathBuf> = subdir.map(|s| repo_dir.join(s));
    let dir: &Path = match subdir_path.as_deref() {
        Some(d) if !d.is_dir() => {
            let _ = cleanup();
            anyhow::bail!("source subdir {:?} not found in {}", subdir.unwrap_or(""), repo_dir.display());
        }
        Some(d) => d,
        None => repo_dir,
    };

    // WI-270: local (non-git) sources carry a deterministic content fingerprint
    // as their identity; git sources keep using resolved_sha (fingerprint None).
    let content_fingerprint = if staging.is_none() {
        Some(crate::plugin_fingerprint::content_fingerprint(dir)?)
    } else {
        None
    };

    // 2. Derive plugin name.
    let plugin_name = plugin_name_from_dir(dir);

    // 3. Scan for SKILL.md files.
    let skills = find_skill_files(dir);

    // WI-268: assess the manifest signature (fail-at-install on a declared but
    // invalid signature). Read-only — shared with the install preview.
    let signature_status = assess_ui_signature(root, dir)?;

    // WI-268: an install preview resolves + assesses WITHOUT writing anything.
    if preview_only {
        let _ = cleanup();
        return Ok(PluginEntry {
            name: plugin_name,
            description: format!("Plugin with {} skill(s)", skills.len()),
            version: "0.1.0".into(),
            skills: skills.iter().map(|f| skill_name_from_file(f)).collect(),
            ui: None,
            source_url: source_url.to_string(),
            resolved_sha,
            source_subdir: subdir.map(|s| s.to_string()),
            installed_at: String::new(),
            signature_status: Some(signature_status.to_string()),
            content_fingerprint: content_fingerprint.clone(),
        });
    }

    // 4. Copy the optional ui/ asset directory (FPM P3) and parse its manifest.
    let ui = install_ui_assets(root, dir, &plugin_name)?;

    if skills.is_empty() && ui.is_none() {
        let _ = cleanup();
        anyhow::bail!("no SKILL.md or ui/ found in {dir:?}");
    }

    // 5. WI-261: copy each whole skill directory with a plugin-prefixed name.
    let sk_dir = root.join(".starriver").join("skills");
    std::fs::create_dir_all(&sk_dir)?;
    let mut skill_names = Vec::new();
    for f in &skills {
        let sname = skill_name_from_file(f);
        let skill_src = f.parent().unwrap_or(dir);
        let target = sk_dir.join(format!("{plugin_name}-{sname}"));
        if target.exists() {
            std::fs::remove_dir_all(&target)?;
        }
        copy_skill_dir(skill_src, &target, skill_src == dir)?;
        skill_names.push(sname);
    }
    let _ = cleanup();

    // 6. Register in plugins.yaml.
    let mut reg = PluginRegistry::with_path(config_path)?;
    let installed_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_default();
    let entry = PluginEntry {
        name: plugin_name,
        description: format!("Plugin with {} skill(s)", skill_names.len()),
        version: "0.1.0".into(),
        skills: skill_names,
        ui,
        source_url: source_url.to_string(),
        resolved_sha,
        source_subdir: subdir.map(|s| s.to_string()),
        installed_at,
        signature_status: Some(signature_status.to_string()),
        content_fingerprint,
    };
    reg.add(entry.clone())?;
    Ok(entry)
}

/// WI-268: read `ui/manifest.json` (if any) and assess its signature against the
/// trust store rooted at `root`. No ui/manifest → unsigned. A declared but invalid
/// signature bails (fail-at-install). Read-only; also used by the install preview.
fn assess_ui_signature(root: &Path, dir: &Path) -> anyhow::Result<&'static str> {
    let manifest_path = dir.join("ui").join("manifest.json");
    if !manifest_path.is_file() {
        return Ok(crate::plugin_sign::STATUS_UNSIGNED);
    }
    let text = std::fs::read_to_string(&manifest_path)?;
    let value: serde_json::Value = serde_json::from_str(&text)?;
    let trust = crate::plugin_trust::TrustStore::with_path(root.join(".starriver").join("trusted-keys.json"));
    let status = crate::plugin_sign::assess_signature(Some(&value), &trust.public_keys())?;
    tracing::info!(dir = %dir.display(), status, "plugin manifest signature assessed");
    Ok(status)
}

/// Copy `<dir>/ui/` assets to `<root>/.starriver/plugins/<name>/ui/` and parse
/// `ui/manifest.json` into a [`PluginUiEntry`]; returns None if there is no ui/ directory.
fn install_ui_assets(root: &Path, dir: &Path, plugin_name: &str) -> anyhow::Result<Option<PluginUiEntry>> {
    let ui_dir = dir.join("ui");
    if !ui_dir.is_dir() {
        return Ok(None);
    }
    let target_root = root
        .join(".starriver")
        .join("plugins")
        .join(plugin_name)
        .join("ui");
    std::fs::create_dir_all(&target_root)?;
    copy_dir(&ui_dir, &target_root)?;

    let manifest_path = ui_dir.join("manifest.json");
    let manifest = if manifest_path.exists() {
        let text = std::fs::read_to_string(&manifest_path)?;
        let manifest: PluginUiEntry = serde_json::from_str(&text)?;
        // WI-252: net.allow patterns are validated (and rejected) at install
        // time — a broken or unsafe grant never reaches the runtime fetch path.
        if let Some(net) = &manifest.net {
            net.validate()?;
        }
        // WI-255: localEngine declaration is validated at install too — an
        // unsafe port/healthPath never reaches the engine proxy.
        if let Some(engine) = &manifest.local_engine {
            engine.validate()?;
        }
        manifest
    } else {
        PluginUiEntry {
            entry: "index.html".into(),
            tabs: Vec::new(),
            permissions: Vec::new(),
            theme: None,
            icon: None,
            background: false,
            max_permission_preset: None,
            net: None,
            local_engine: None,
            signature: None,
        }
    };
    // The entry must stay inside ui/ (reject path traversal).
    if !is_safe_relative(&manifest.entry) || !target_root.join(&manifest.entry).is_file() {
        anyhow::bail!(
            "plugin ui manifest entry must be a file inside ui/: {}",
            manifest.entry
        );
    }
    if let Some(theme) = manifest.theme.as_deref() {
        if !is_safe_relative(theme) || !target_root.join(theme).is_file() {
            anyhow::bail!("plugin ui theme must be a file inside ui/: {theme}");
        }
    }
    Ok(Some(manifest))
}

/// A relative path must be a plain filename/subdirectory; reject `..`, absolute paths, and empty strings.
pub(crate) fn is_safe_relative(path: &str) -> bool {
    !path.is_empty()
        && !Path::new(path).is_absolute()
        && path
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            std::fs::create_dir_all(&target)?;
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Uninstall a plugin from the user's HOME dirs. See [`uninstall_plugin_from`].
pub fn uninstall_plugin(name: &str) -> anyhow::Result<()> {
    uninstall_plugin_from(&home_dir(), name)
}

/// Uninstall a plugin rooted at `root`.
fn uninstall_plugin_from(root: &Path, name: &str) -> anyhow::Result<()> {
    let mut reg = PluginRegistry::with_path(root.join(".starriver").join("plugins.yaml"))?;
    let entry = reg
        .get(name)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("plugin not installed: {name}"))?;
    let sk_dir = root.join(".starriver").join("skills");
    for s in &entry.skills {
        let target = sk_dir.join(format!("{name}-{s}"));
        if target.exists() {
            std::fs::remove_dir_all(&target)?;
        }
    }
    // FPM P3: remove the UI asset directory (including the theme).
    let ui_dir = root.join(".starriver").join("plugins").join(name);
    if ui_dir.exists() {
        std::fs::remove_dir_all(&ui_dir)?;
    }
    reg.remove(name)?;
    Ok(())
}

/// WI-261: one file-level change in an update summary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginFileChange {
    /// Unified relative path: `skills/<plugin>-<skill>/…` or `ui/…`.
    pub path: String,
    /// `added` | `removed` | `modified`.
    pub kind: String,
}

/// WI-261: result of `plugins.update` (dry-run preview or applied).
#[derive(Debug, Clone)]
pub struct PluginUpdateOutcome {
    /// The registry entry AFTER the operation (unchanged entry for dry-run).
    pub entry: PluginEntry,
    pub old_sha: Option<String>,
    pub new_sha: Option<String>,
    pub changes: Vec<PluginFileChange>,
}

/// Update a plugin from its recorded source (HOME-rooted). See [`update_plugin_into`].
pub fn update_plugin(name: &str, dry_run: bool) -> anyhow::Result<PluginUpdateOutcome> {
    update_plugin_into(&home_dir(), name, dry_run)
}

/// WI-261: pull the recorded source fresh (git → latest HEAD, ignoring the old
/// lock — updating IS pulling new; local dir → current contents), compute a
/// file-level change summary, and (unless `dry_run`) swap the installed bits
/// and re-lock the SHA. Widget state is deliberately NOT touched (that is the
/// difference from uninstall+reinstall). The registry is written last, so a
/// mid-apply failure leaves the old entry recorded and the update retryable.
fn update_plugin_into(root: &Path, name: &str, dry_run: bool) -> anyhow::Result<PluginUpdateOutcome> {
    let config_path = root.join(".starriver").join("plugins.yaml");
    let mut reg = PluginRegistry::with_path(config_path.clone())?;
    let old = reg
        .get(name)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("plugin not installed: {name}"))?;
    let old_sha = old.resolved_sha.clone();

    // 1. Resolve the NEW source bits.
    let source_path = Path::new(&old.source_url);
    let staging: Option<PathBuf> = if source_path.is_dir() {
        None
    } else {
        let staging_dir = root.join(".starriver").join("plugins-src").join(name);
        if staging_dir.exists() {
            std::fs::remove_dir_all(&staging_dir)?;
        }
        git_clone_head(&old.source_url, &staging_dir)?;
        Some(staging_dir)
    };
    // WI-264: keep resolving the recorded subdirectory of the (git) source.
    let repo_dir = staging.as_deref().unwrap_or(source_path);
    let new_sha = if staging.is_some() { git_head_sha(repo_dir) } else { None };
    let cleanup = || -> std::io::Result<()> {
        if let Some(st) = &staging {
            std::fs::remove_dir_all(st)?;
        }
        Ok(())
    };
    let subdir_path: Option<PathBuf> = old.source_subdir.as_deref().map(|s| repo_dir.join(s));
    let dir: &Path = match subdir_path.as_deref() {
        Some(d) if !d.is_dir() => {
            let _ = cleanup();
            anyhow::bail!("update source subdir {:?} no longer exists in {}", old.source_subdir.clone().unwrap_or_default(), old.source_url);
        }
        Some(d) => d,
        None => repo_dir,
    };
    if !dir.is_dir() {
        let _ = cleanup();
        anyhow::bail!("update source no longer exists: {}", old.source_url);
    }

    // WI-270: recompute the local-source content fingerprint (git → None).
    let new_content_fingerprint = if staging.is_none() {
        Some(crate::plugin_fingerprint::content_fingerprint(dir)?)
    } else {
        None
    };

    // 2. Scan + validate the new source.
    let skills = find_skill_files(dir);
    if skills.is_empty() && !dir.join("ui").is_dir() {
        let _ = cleanup();
        anyhow::bail!("no SKILL.md or ui/ found in {dir:?}");
    }

    // 3. File-level diff (content length + hash), independent of git history —
    //    works for shallow clones and local sources alike.
    let mut old_manifest = std::collections::BTreeMap::new();
    let sk_dir = root.join(".starriver").join("skills");
    for s in &old.skills {
        let d = sk_dir.join(format!("{name}-{s}"));
        if d.is_dir() {
            manifest_dir(&d, &format!("skills/{name}-{s}"), false, &mut old_manifest);
        }
    }
    let old_ui = root.join(".starriver").join("plugins").join(name).join("ui");
    if old_ui.is_dir() {
        manifest_dir(&old_ui, "ui", false, &mut old_manifest);
    }
    let mut new_manifest = std::collections::BTreeMap::new();
    let mut new_skill_names: Vec<String> = Vec::new();
    for f in &skills {
        let sname = skill_name_from_file(f);
        let skill_src = f.parent().unwrap_or(dir);
        manifest_dir(skill_src, &format!("skills/{name}-{sname}"), skill_src == dir, &mut new_manifest);
        new_skill_names.push(sname);
    }
    if dir.join("ui").is_dir() {
        manifest_dir(&dir.join("ui"), "ui", false, &mut new_manifest);
    }
    let mut changes: Vec<PluginFileChange> = Vec::new();
    for (path, sig) in &new_manifest {
        match old_manifest.get(path) {
            None => changes.push(PluginFileChange { path: path.clone(), kind: "added".into() }),
            Some(old_sig) if old_sig != sig => {
                changes.push(PluginFileChange { path: path.clone(), kind: "modified".into() })
            }
            _ => {}
        }
    }
    for path in old_manifest.keys() {
        if !new_manifest.contains_key(path) {
            changes.push(PluginFileChange { path: path.clone(), kind: "removed".into() });
        }
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));

    // WI-268: assess the NEW manifest signature (fail-at-update on invalid),
    // and surface the new status even in the dry-run preview.
    let new_signature_status = assess_ui_signature(root, dir)?;
    if dry_run {
        let _ = cleanup();
        let mut preview = old.clone();
        preview.signature_status = Some(new_signature_status.to_string());
        preview.content_fingerprint = new_content_fingerprint.clone();
        return Ok(PluginUpdateOutcome { entry: preview, old_sha, new_sha, changes });
    }

    // 4. Apply: stage each new skill dir, then swap; drop stale skills; refresh
    //    ui assets; write the registry LAST (re-lock SHA).
    for f in &skills {
        let sname = skill_name_from_file(f);
        let skill_src = f.parent().unwrap_or(dir);
        let final_dst = sk_dir.join(format!("{name}-{sname}"));
        let stage_dst = sk_dir.join(format!(".staging-{name}-{sname}"));
        if stage_dst.exists() {
            std::fs::remove_dir_all(&stage_dst)?;
        }
        copy_skill_dir(skill_src, &stage_dst, skill_src == dir)?;
        if final_dst.exists() {
            std::fs::remove_dir_all(&final_dst)?;
        }
        std::fs::rename(&stage_dst, &final_dst)?;
    }
    for s in &old.skills {
        if !new_skill_names.contains(s) {
            let p = sk_dir.join(format!("{name}-{s}"));
            if p.exists() {
                std::fs::remove_dir_all(&p)?;
            }
        }
    }
    if old_ui.exists() {
        std::fs::remove_dir_all(&old_ui)?;
    }
    let ui = install_ui_assets(root, dir, name)?;
    let _ = cleanup();

    let installed_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_default();
    let entry = PluginEntry {
        name: name.to_string(),
        description: format!("Plugin with {} skill(s)", new_skill_names.len()),
        version: old.version.clone(),
        skills: new_skill_names,
        ui,
        source_url: old.source_url.clone(),
        resolved_sha: new_sha.clone(),
        source_subdir: old.source_subdir.clone(),
        installed_at,
        signature_status: Some(new_signature_status.to_string()),
        content_fingerprint: new_content_fingerprint.clone(),
    };
    reg.add(entry.clone())?;
    Ok(PluginUpdateOutcome { entry, old_sha, new_sha, changes })
}

/// WI-261: collect `path → (len, content-hash)` for a directory tree, using the
/// same exclusions as the skill copy (`.git`, symlinks; top-level `ui/` when
/// `top_level`). Keys are `<prefix>/<relative path>`.
fn manifest_dir(
    base: &Path,
    prefix: &str,
    top_level: bool,
    out: &mut std::collections::BTreeMap<String, (u64, u64)>,
) {
    use std::hash::{Hash, Hasher};
    let Ok(entries) = std::fs::read_dir(base) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" || (top_level && name_str == "ui") {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        let key = format!("{prefix}/{}", name_str);
        if meta.is_dir() {
            manifest_dir(&path, &key, false, out);
        } else if let Ok(bytes) = std::fs::read(&path) {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            bytes.hash(&mut h);
            out.insert(key, (bytes.len() as u64, h.finish()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugins_file(root: &Path) -> PathBuf {
        root.join(".starriver").join("plugins.yaml")
    }

    #[test]
    fn registry_add_get_remove() {
        let root = tempfile::tempdir().unwrap();
        let mut reg = PluginRegistry::with_path(plugins_file(root.path())).unwrap();
        assert!(reg.list().is_empty());
        reg.add(PluginEntry {
            name: "p1".into(),
            description: "d".into(),
            version: "0.1".into(),
            skills: vec!["s1".into()],
            ui: None,
            source_url: "/x".into(),
            resolved_sha: None,
            source_subdir: None,
            installed_at: "0".into(),
            signature_status: None,
            content_fingerprint: None,
        })
        .unwrap();
        assert_eq!(reg.list().len(), 1);
        assert!(reg.get("p1").is_some());
        reg.remove("p1").unwrap();
        assert!(reg.list().is_empty());
    }

    #[test]
    fn registry_persists() {
        let root = tempfile::tempdir().unwrap();
        {
            let mut reg = PluginRegistry::with_path(plugins_file(root.path())).unwrap();
            reg.add(PluginEntry {
                name: "p".into(),
                description: "d".into(),
                version: "0.1".into(),
                skills: vec!["a".into(), "b".into()],
                ui: None,
                source_url: "/src".into(),
                resolved_sha: None,
                source_subdir: None,
                installed_at: "1".into(),
                signature_status: None,
                content_fingerprint: None,
            })
            .unwrap();
        }
        let reg = PluginRegistry::with_path(plugins_file(root.path())).unwrap();
        assert_eq!(reg.list().len(), 1);
        assert_eq!(reg.get("p").unwrap().skills, vec!["a", "b"]);
    }

    #[test]
    fn frontmatter_name_parsed() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("SKILL.md");
        std::fs::write(&f, "---\nname: my-skill\ndescription: x\n---\n\nbody\n").unwrap();
        assert_eq!(frontmatter_name(&f).as_deref(), Some("my-skill"));
    }

    #[test]
    fn install_from_local_dir_copies_skills() {
        let root = tempfile::tempdir().unwrap();
        // Build a fake plugin dir with two skills.
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("write-book")).unwrap();
        std::fs::write(
            src.path().join("write-book").join("SKILL.md"),
            "---\nname: write-book\n---\n\n# Write Book\n",
        )
        .unwrap();
        std::fs::create_dir_all(src.path().join("outline")).unwrap();
        std::fs::write(
            src.path().join("outline").join("SKILL.md"),
            "---\nname: outline\n---\n\n# Outline\n",
        )
        .unwrap();

        let entry = install_plugin_into(root.path(), src.path().to_str().unwrap()).unwrap();
        // Plugin name from the dir basename.
        let dir_name = src
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert_eq!(entry.name, dir_name);
        assert_eq!(entry.skills.len(), 2);
        assert!(entry.skills.contains(&"write-book".into()));

        // Skills copied with plugin prefix.
        let sk = root.path().join(".starriver").join("skills");
        assert!(sk
            .join(format!("{dir_name}-write-book"))
            .join("SKILL.md")
            .exists());
        assert!(sk
            .join(format!("{dir_name}-outline"))
            .join("SKILL.md")
            .exists());

        // Registered in plugins.yaml.
        let reg = PluginRegistry::with_path(plugins_file(root.path())).unwrap();
        assert!(reg.get(&dir_name).is_some());
    }

    #[test]
    fn install_rejects_dir_without_skills() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        assert!(install_plugin_into(root.path(), src.path().to_str().unwrap()).is_err());
    }

    #[test]
    fn install_copies_ui_assets_and_manifest() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("ui")).unwrap();
        std::fs::write(
            src.path().join("ui").join("index.html"),
            "<!doctype html><script src=\"main.js\"></script>",
        )
        .unwrap();
        std::fs::write(src.path().join("ui").join("main.js"), "window.hello = 1;").unwrap();
        std::fs::write(
            src.path().join("ui").join("manifest.json"),
            r#"{
                "entry": "index.html",
                "tabs": [{ "id": "board", "title": "Board", "titles": { "en": "Board", "zh": "看板" } }],
                "permissions": ["session:read"],
                "theme": "theme.css"
            }"#,
        )
        .unwrap();
        std::fs::write(
            src.path().join("ui").join("theme.css"),
            ":root { --bg: #111; }",
        )
        .unwrap();

        let entry = install_plugin_into(root.path(), src.path().to_str().unwrap()).unwrap();
        let ui = entry.ui.expect("ui manifest recorded");
        assert_eq!(ui.entry, "index.html");
        assert_eq!(ui.tabs.len(), 1);
        assert_eq!(ui.tabs[0].id, "board");
        // Manifest-level i18n: per-language titles survive the parse + copy roundtrip.
        assert_eq!(ui.tabs[0].titles.get("zh").map(String::as_str), Some("看板"));
        assert_eq!(ui.permissions, vec!["session:read"]);
        assert_eq!(ui.theme.as_deref(), Some("theme.css"));
        // P1: no `background` declaration → fail-closed default (no session spawning).
        assert!(!ui.background);

        let dir_name = src
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let ui_dir = root
            .path()
            .join(".starriver")
            .join("plugins")
            .join(&dir_name)
            .join("ui");
        assert!(ui_dir.join("index.html").exists());
        assert!(ui_dir.join("main.js").exists());
        assert!(ui_dir.join("theme.css").exists());
    }

    /// WI-268: write a local plugin source with a ui/manifest.json, signed with
    /// `seed` when given. Returns the base64 public key (empty when unsigned).
    fn write_plugin_src(src: &Path, seed: Option<u8>) -> String {
        use base64::Engine;
        std::fs::create_dir_all(src.join("ui")).unwrap();
        std::fs::write(src.join("ui").join("index.html"), "<!doctype html>").unwrap();
        let mut manifest = serde_json::json!({
            "entry": "index.html",
            "tabs": [{"id": "board", "title": "Board"}],
            "permissions": ["session:read"],
        });
        let mut pk_b64 = String::new();
        if let Some(seed) = seed {
            use ed25519_dalek::{Signer, SigningKey};
            let sk = SigningKey::from_bytes(&[seed; 32]);
            pk_b64 = base64::engine::general_purpose::STANDARD.encode(sk.verifying_key().to_bytes());
            let payload = crate::plugin_sign::canonical_manifest_bytes(&manifest);
            let sig = sk.sign(&payload);
            manifest["signature"] = serde_json::json!({
                "publicKey": pk_b64,
                "value": base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
            });
        }
        std::fs::write(src.join("ui").join("manifest.json"), serde_json::to_string(&manifest).unwrap()).unwrap();
        pk_b64
    }

    fn trust_store(root: &Path) -> crate::plugin_trust::TrustStore {
        crate::plugin_trust::TrustStore::with_path(root.join(".starriver").join("trusted-keys.json"))
    }

    #[test]
    fn install_unsigned_plugin_marks_unsigned() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        write_plugin_src(src.path(), None);
        let entry = install_plugin_from(root.path(), src.path().to_str().unwrap(), None).unwrap();
        assert_eq!(entry.signature_status.as_deref(), Some("unsigned"));
    }

    #[test]
    fn install_signed_plugin_untrusted_then_trusted() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let pk = write_plugin_src(src.path(), Some(9));
        let entry = install_plugin_from(root.path(), src.path().to_str().unwrap(), None).unwrap();
        assert_eq!(entry.signature_status.as_deref(), Some("signed-untrusted"));
        // Import the key → reinstall now assesses as trusted.
        trust_store(root.path()).add(&pk, Some("dev".into())).unwrap();
        let entry2 = install_plugin_from(root.path(), src.path().to_str().unwrap(), None).unwrap();
        assert_eq!(entry2.signature_status.as_deref(), Some("signed-trusted"));
    }

    #[test]
    fn install_tampered_signed_plugin_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        write_plugin_src(src.path(), Some(9));
        // Tamper the body, keep the (now-mismatched) signature.
        let mp = src.path().join("ui").join("manifest.json");
        let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&mp).unwrap()).unwrap();
        v["permissions"] = serde_json::json!(["danger-full-access"]);
        std::fs::write(&mp, serde_json::to_string(&v).unwrap()).unwrap();
        let err = install_plugin_from(root.path(), src.path().to_str().unwrap(), None).unwrap_err();
        assert!(err.to_string().contains("signature"), "{err}");
        // Nothing registered.
        assert!(PluginRegistry::with_path(root.path().join(".starriver").join("plugins.yaml"))
            .map(|r| r.list().is_empty()).unwrap_or(true));
    }

    #[test]
    fn install_preview_assesses_without_writing() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        write_plugin_src(src.path(), Some(9));
        let entry = preview_plugin_from(root.path(), src.path().to_str().unwrap(), None).unwrap();
        assert_eq!(entry.signature_status.as_deref(), Some("signed-untrusted"));
        // No registry, no copied assets.
        assert!(!root.path().join(".starriver").join("plugins.yaml").exists());
        assert!(!root.path().join(".starriver").join("plugins").exists());
    }

    #[test]
    fn update_rejects_tampered_signature() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        write_plugin_src(src.path(), Some(9));
        let entry = install_plugin_from(root.path(), src.path().to_str().unwrap(), None).unwrap();
        // Tamper the source manifest after install.
        let mp = src.path().join("ui").join("manifest.json");
        let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&mp).unwrap()).unwrap();
        v["entry"] = serde_json::json!("index.html");
        v["permissions"] = serde_json::json!(["session:read", "task:run"]);
        std::fs::write(&mp, serde_json::to_string(&v).unwrap()).unwrap();
        let err = update_plugin_into(root.path(), &entry.name, false).unwrap_err();
        assert!(err.to_string().contains("signature"), "{err}");
    }

    /// WI-270: a local (non-git) install records a stable content fingerprint and
    /// no resolved_sha; reinstalling identical content yields the same fingerprint.
    #[test]
    fn local_install_records_stable_content_fingerprint() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("skill")).unwrap();
        std::fs::write(src.path().join("skill").join("SKILL.md"), "---\nname: skill\n---\nv1\n").unwrap();
        let entry = install_plugin_from(root.path(), src.path().to_str().unwrap(), None).unwrap();
        assert!(entry.resolved_sha.is_none(), "local source has no SHA");
        let fp = entry.content_fingerprint.clone().expect("local fingerprint recorded");
        assert_eq!(fp.len(), 64);
        let again = install_plugin_from(root.path(), src.path().to_str().unwrap(), None).unwrap();
        assert_eq!(again.content_fingerprint.as_deref(), Some(fp.as_str()), "stable across reinstall");
    }

    /// WI-270: local update preview reports no changes when content is unchanged,
    /// and a file-level diff + new fingerprint after the source changes.
    #[test]
    fn local_update_preview_diffs_on_change_and_empty_when_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("skill")).unwrap();
        let skill = src.path().join("skill").join("SKILL.md");
        std::fs::write(&skill, "---\nname: skill\n---\nv1\n").unwrap();
        let entry = install_plugin_from(root.path(), src.path().to_str().unwrap(), None).unwrap();
        let preview = update_plugin_into(root.path(), &entry.name, true).unwrap();
        assert!(preview.changes.is_empty(), "unchanged source → up to date");
        assert_eq!(preview.entry.content_fingerprint, entry.content_fingerprint);
        std::fs::write(&skill, "---\nname: skill\n---\nv2\n").unwrap();
        let preview2 = update_plugin_into(root.path(), &entry.name, true).unwrap();
        assert!(!preview2.changes.is_empty(), "changed source → diff");
        assert!(preview2.changes.iter().any(|c| c.kind == "modified"));
        assert_ne!(preview2.entry.content_fingerprint, entry.content_fingerprint);
        let applied = update_plugin_into(root.path(), &entry.name, false).unwrap();
        assert_eq!(applied.entry.content_fingerprint, preview2.entry.content_fingerprint);
    }

    /// P1: `background: true` in the UI manifest is the explicit opt-in to
    /// spawning host sessions from the plugin frame; it survives install.
    #[test]
    fn install_parses_background_opt_in() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("ui")).unwrap();
        std::fs::write(src.path().join("ui").join("index.html"), "x").unwrap();
        std::fs::write(
            src.path().join("ui").join("manifest.json"),
            r#"{ "entry": "index.html", "tabs": [], "permissions": ["session:execute"], "background": true }"#,
        )
        .unwrap();
        let entry = install_plugin_into(root.path(), src.path().to_str().unwrap()).unwrap();
        assert!(entry.ui.expect("ui").background);
    }

    /// P2: `maxPermissionPreset` is the manifest-level autonomy ceiling the
    /// bridge enforces; undeclared → None (bridge treats it as `manual`).
    #[test]
    fn install_parses_max_permission_preset() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("ui")).unwrap();
        std::fs::write(src.path().join("ui").join("index.html"), "x").unwrap();
        std::fs::write(
            src.path().join("ui").join("manifest.json"),
            r#"{ "entry": "index.html", "tabs": [], "permissions": ["task:run"], "maxPermissionPreset": "auto" }"#,
        )
        .unwrap();
        let entry = install_plugin_into(root.path(), src.path().to_str().unwrap()).unwrap();
        assert_eq!(
            entry.ui.expect("ui").max_permission_preset.as_deref(),
            Some("auto")
        );

        // Undeclared → None (fail-closed manual ceiling at the bridge).
        let root2 = tempfile::tempdir().unwrap();
        let src2 = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src2.path().join("ui")).unwrap();
        std::fs::write(src2.path().join("ui").join("index.html"), "x").unwrap();
        std::fs::write(
            src2.path().join("ui").join("manifest.json"),
            r#"{ "entry": "index.html", "tabs": [] }"#,
        )
        .unwrap();
        let entry2 = install_plugin_into(root2.path(), src2.path().to_str().unwrap()).unwrap();
        assert_eq!(entry2.ui.expect("ui").max_permission_preset, None);
    }

    #[test]
    fn install_rejects_ui_entry_traversal() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("ui")).unwrap();
        std::fs::write(src.path().join("ui").join("index.html"), "x").unwrap();
        std::fs::write(
            src.path().join("ui").join("manifest.json"),
            r#"{ "entry": "../evil.html", "tabs": [] }"#,
        )
        .unwrap();
        assert!(install_plugin_into(root.path(), src.path().to_str().unwrap()).is_err());
    }

    #[test]
    fn ui_only_plugin_is_allowed() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("ui")).unwrap();
        std::fs::write(src.path().join("ui").join("index.html"), "x").unwrap();
        std::fs::write(
            src.path().join("ui").join("manifest.json"),
            r#"{ "entry": "index.html", "tabs": [{ "id": "t", "title": "T" }], "permissions": [] }"#,
        )
        .unwrap();
        let entry = install_plugin_into(root.path(), src.path().to_str().unwrap()).unwrap();
        assert!(entry.ui.is_some());
        assert!(entry.skills.is_empty());
    }

    #[test]
    fn uninstall_removes_skills_and_registry() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("s1")).unwrap();
        std::fs::write(
            src.path().join("s1").join("SKILL.md"),
            "---\nname: s1\n---\n\nbody\n",
        )
        .unwrap();
        let entry = install_plugin_into(root.path(), src.path().to_str().unwrap()).unwrap();
        let sk = root.path().join(".starriver").join("skills");
        assert!(sk.join(format!("{}-s1", entry.name)).exists());

        uninstall_plugin_from(root.path(), &entry.name).unwrap();
        assert!(!sk.join(format!("{}-s1", entry.name)).exists());
        assert!(PluginRegistry::with_path(plugins_file(root.path()))
            .unwrap()
            .get(&entry.name)
            .is_none());
    }

    #[test]
    fn derive_plugin_name_from_url() {
        assert_eq!(
            derive_plugin_name("https://github.com/a/writing.git"),
            "writing"
        );
        assert_eq!(
            derive_plugin_name("git@github.com:a/writing.git"),
            "writing"
        );
        assert_eq!(derive_plugin_name("/local/path/to/writing"), "writing");
    }

    /// Closed-loop check against the bundled xhs-seeding plugin: install from the
    /// real fixture, assert skills + UI manifest land correctly, then uninstall
    /// and assert full cleanup. The plugin source lives outside this repo
    /// (`~/Documents/Projects/starplugins/xhs-seeding`); skipped when no
    /// candidate fixture is present (e.g. CI, sparse checkouts).
    #[test]
    fn xhs_seeding_plugin_install_uninstall_roundtrip() {
        let candidates = [
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/xhs-seeding"),
            home_dir().join("Documents").join("Projects").join("starplugins").join("xhs-seeding"),
        ];
        let fixture = match candidates.iter().find(|p| p.is_dir()) {
            Some(p) => p.clone(),
            None => return,
        };
        let root = tempfile::tempdir().unwrap();
        let entry =
            install_plugin_into(root.path(), fixture.to_str().unwrap()).unwrap();

        assert_eq!(entry.name, "xhs-seeding");
        let mut skills = entry.skills.clone();
        skills.sort();
        assert_eq!(
            skills,
            vec![
                "xhs-compliance",
                "xhs-cover",
                "xhs-note-writing",
                "xhs-persona",
                "xhs-title-hooks",
                "xhs-topic-research",
                "xhs-workflow",
            ]
        );

        let sk = root.path().join(".starriver").join("skills");
        for s in &entry.skills {
            let dir = sk.join(format!("xhs-seeding-{}", s));
            assert!(dir.join("SKILL.md").exists(), "missing {}", dir.display());
        }

        let ui = entry.ui.as_ref().expect("ui manifest must be present");
        assert_eq!(ui.entry, "index.html");
        assert_eq!(ui.tabs.len(), 1);
        assert_eq!(ui.tabs[0].id, "workbench");
        assert!(ui.theme.is_some());
        // WI-260：xhs 直生成迁移到 pluginTask 通道（task:run / task:read；旧
        // session:read / session:execute 裸会话写法已被 sessionSpawnDenied 止血）。
        // WI-273：追加 widget:state（状态持久化），仍不含裸会话权限。
        assert!(ui
            .permissions
            .iter()
            .all(|p| p == "task:run" || p == "task:read" || p == "widget:state"));
        let ui_dir = root.path().join(".starriver").join("plugins").join("xhs-seeding");
        assert!(ui_dir.join("ui").join("index.html").exists());
        assert!(ui_dir.join("ui").join("theme.css").exists());

        uninstall_plugin_from(root.path(), "xhs-seeding").unwrap();
        assert!(!ui_dir.exists());
        for s in &entry.skills {
            assert!(!sk.join(format!("xhs-seeding-{}", s)).exists());
        }
        assert!(PluginRegistry::with_path(plugins_file(root.path()))
            .unwrap()
            .get("xhs-seeding")
            .is_none());
    }

    // ── WI-255: localEngine declaration ──────────────────────────────────

    #[test]
    fn local_engine_manifest_parses_camel_and_snake() {
        let camel: PluginUiEntry = serde_json::from_str(
            r#"{"entry":"index.html","tabs":[],"localEngine":{"port":8765,"healthPath":"/health","startCommand":"videocut serve"}}"#,
        )
        .unwrap();
        let engine = camel.local_engine.expect("localEngine must parse");
        assert_eq!(engine.port, 8765);
        assert_eq!(engine.health_path.as_deref(), Some("/health"));
        assert_eq!(engine.start_command.as_deref(), Some("videocut serve"));
        engine.validate().unwrap();

        let snake: PluginUiEntry = serde_json::from_str(
            r#"{"entry":"index.html","tabs":[],"local_engine":{"port":9000,"health_path":"/hz"}}"#,
        )
        .unwrap();
        assert_eq!(snake.local_engine.unwrap().port, 9000);

        // Absent ⇒ None (legacy manifests keep the exact same shape).
        let legacy: PluginUiEntry =
            serde_json::from_str(r#"{"entry":"index.html","tabs":[]}"#).unwrap();
        assert!(legacy.local_engine.is_none());
    }

    #[test]
    fn local_engine_validation_rejects_unsafe_declarations() {
        // System-service ports are off limits.
        let mut e = LocalEngineEntry { port: 80, health_path: None, start_command: None };
        assert!(e.validate().is_err());
        e.port = 1023;
        assert!(e.validate().is_err());
        e.port = 1024;
        assert!(e.validate().is_ok());
        e.port = 65535;
        assert!(e.validate().is_ok());
        // healthPath must be an absolute path.
        e.health_path = Some("health".into());
        assert!(e.validate().is_err());
        e.health_path = Some("/health".into());
        assert!(e.validate().is_ok());
    }

    #[test]
    fn install_rejects_bad_local_engine_port() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("ui")).unwrap();
        std::fs::write(src.path().join("ui").join("index.html"), "<!doctype html>").unwrap();
        std::fs::write(
            src.path().join("ui").join("manifest.json"),
            r#"{"entry":"index.html","tabs":[],"localEngine":{"port":22}}"#,
        )
        .unwrap();
        let err = install_plugin_into(root.path(), src.path().to_str().unwrap()).unwrap_err();
        assert!(err.to_string().contains("localEngine.port"), "{err}");
    }

    #[test]
    fn install_accepts_local_engine_and_persists_it() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("ui")).unwrap();
        std::fs::write(src.path().join("ui").join("index.html"), "<!doctype html>").unwrap();
        std::fs::write(
            src.path().join("ui").join("manifest.json"),
            r#"{"entry":"index.html","tabs":[],"localEngine":{"port":8765,"healthPath":"/health"}}"#,
        )
        .unwrap();
        let entry = install_plugin_into(root.path(), src.path().to_str().unwrap()).unwrap();
        let engine = entry.ui.unwrap().local_engine.expect("engine persisted");
        assert_eq!(engine.port, 8765);
        // Round-trips through plugins.yaml.
        let reg = PluginRegistry::with_path(plugins_file(root.path())).unwrap();
        let reloaded = reg.get(&entry.name).unwrap().ui.as_ref().unwrap().local_engine.clone().unwrap();
        assert_eq!(reloaded.port, 8765);
        assert_eq!(reloaded.health_path.as_deref(), Some("/health"));
    }

    // ── WI-261: full skill-directory copy + SHA locking ──

    /// Build a source plugin whose skill carries scripts/references/assets.
    fn multi_file_skill_src(src: &Path) {
        let skill = src.join("rich-skill");
        std::fs::create_dir_all(skill.join("scripts")).unwrap();
        std::fs::create_dir_all(skill.join("references").join("deep")).unwrap();
        std::fs::create_dir_all(skill.join("assets")).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: rich-skill\nallowed-tools: Bash\nlicense: MIT\n---\nbody\n",
        )
        .unwrap();
        std::fs::write(skill.join("scripts").join("run.sh"), "#!/bin/sh\necho hi\n").unwrap();
        std::fs::write(skill.join("references").join("deep").join("notes.md"), "ref").unwrap();
        std::fs::write(skill.join("assets").join("logo.bin"), [0u8, 1, 2, 255]).unwrap();
    }

    #[test]
    fn install_copies_full_skill_directory_verbatim() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        multi_file_skill_src(src.path());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let p = src.path().join("rich-skill").join("scripts").join("run.sh");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let entry = install_plugin_into(root.path(), src.path().to_str().unwrap()).unwrap();
        assert_eq!(entry.skills, vec!["rich-skill"]);
        assert!(entry.resolved_sha.is_none(), "local source has no SHA");
        let dst = root.path().join(".starriver").join("skills").join(format!("{}-rich-skill", entry.name));
        // Every file present, byte-identical (frontmatter unknown fields pass through).
        for rel in ["SKILL.md", "scripts/run.sh", "references/deep/notes.md", "assets/logo.bin"] {
            let a = std::fs::read(src.path().join("rich-skill").join(rel)).unwrap();
            let b = std::fs::read(dst.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
            assert_eq!(a, b, "{rel} content differs");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dst.join("scripts").join("run.sh")).unwrap().permissions().mode();
            assert!(mode & 0o111 != 0, "executable bit lost: {mode:o}");
        }
        // WI-261: uninstall removes the WHOLE directory (scripts included).
        uninstall_plugin_from(root.path(), &entry.name).unwrap();
        assert!(!dst.exists());
    }

    #[test]
    fn install_skips_git_dir_and_symlinks() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        multi_file_skill_src(src.path());
        let skill = src.path().join("rich-skill");
        std::fs::create_dir_all(skill.join(".git")).unwrap();
        std::fs::write(skill.join(".git").join("HEAD"), "ref: refs/heads/main").unwrap();
        // A symlink escaping the skill dir must NOT be copied.
        let outside = src.path().join("outside.txt");
        std::fs::write(&outside, "secret").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, skill.join("escape.txt")).unwrap();
        let entry = install_plugin_into(root.path(), src.path().to_str().unwrap()).unwrap();
        let dst = root.path().join(".starriver").join("skills").join(format!("{}-rich-skill", entry.name));
        assert!(!dst.join(".git").exists());
        assert!(!dst.join("escape.txt").exists());
        assert!(dst.join("SKILL.md").exists());
    }

    #[test]
    fn root_level_skill_excludes_top_ui() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        // SKILL.md at the source root; ui/ travels its own channel.
        std::fs::write(src.path().join("SKILL.md"), "---\nname: rootskill\n---\n").unwrap();
        std::fs::create_dir_all(src.path().join("ui")).unwrap();
        std::fs::write(src.path().join("ui").join("index.html"), "<!doctype html>").unwrap();
        std::fs::write(src.path().join("ui").join("manifest.json"), r#"{"entry":"index.html","tabs":[]}"#).unwrap();
        let entry = install_plugin_into(root.path(), src.path().to_str().unwrap()).unwrap();
        let dst = root.path().join(".starriver").join("skills").join(format!("{}-rootskill", entry.name));
        assert!(dst.join("SKILL.md").exists());
        assert!(!dst.join("ui").exists(), "top-level ui/ must not leak into the skill dir");
        assert!(entry.ui.is_some());
    }

    #[test]
    fn old_plugins_yaml_without_resolved_sha_loads() {
        let root = tempfile::tempdir().unwrap();
        let cfg = plugins_file(root.path());
        std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        std::fs::write(
            &cfg,
            "- name: legacy\n  description: d\n  version: '0.1'\n  skills: [s]\n  source_url: /x\n  installed_at: '0'\n",
        )
        .unwrap();
        let reg = PluginRegistry::with_path(cfg).unwrap();
        let p = reg.get("legacy").expect("legacy entry loads");
        assert!(p.resolved_sha.is_none());
    }

    /// Create a local git repo containing one skill; returns (repo path, HEAD sha).
    fn git_skill_repo(dir: &Path, body: &str) -> String {
        std::fs::create_dir_all(dir.join("gitskill")).unwrap();
        std::fs::write(dir.join("gitskill").join("SKILL.md"), format!("---\nname: gitskill\n---\n{body}\n")).unwrap();
        let run = |args: &[&str]| {
            let ok = Command::new("git").args(args).current_dir(dir).status().unwrap().success();
            assert!(ok, "git {args:?} failed");
        };
        run(&["init", "-q"]);
        run(&["add", "."]);
        run(&["-c", "user.name=test", "-c", "user.email=test@example.com", "commit", "-q", "-m", "init"]);
        let out = Command::new("git").args(["rev-parse", "HEAD"]).current_dir(dir).output().unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn git_available() -> bool {
        Command::new("git").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
    }

    #[test]
    fn git_install_locks_sha_and_reinstall_is_deterministic() {
        if !git_available() { return; }
        let root = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let sha1 = git_skill_repo(repo.path(), "v1");
        let url = format!("file://{}", repo.path().display());

        let e1 = install_plugin_into(root.path(), &url).unwrap();
        assert_eq!(e1.resolved_sha.as_deref(), Some(sha1.as_str()));
        let skill_md = root.path().join(".starriver").join("skills").join(format!("{}-gitskill", e1.name)).join("SKILL.md");
        assert!(std::fs::read_to_string(&skill_md).unwrap().contains("v1"));

        // Upstream moves to v2…
        std::fs::write(repo.path().join("gitskill").join("SKILL.md"), "---\nname: gitskill\n---\nv2\n").unwrap();
        let run = |args: &[&str]| {
            let ok = Command::new("git").args(args).current_dir(repo.path()).status().unwrap().success();
            assert!(ok, "git {args:?} failed");
        };
        run(&["add", "."]);
        run(&["-c", "user.name=test", "-c", "user.email=test@example.com", "commit", "-q", "-m", "v2"]);
        let out = Command::new("git").args(["rev-parse", "HEAD"]).current_dir(repo.path()).output().unwrap();
        let sha2 = String::from_utf8(out.stdout).unwrap().trim().to_string();
        assert_ne!(sha1, sha2);

        // …but a plain reinstall reuses the locked SHA (deterministic).
        let e2 = install_plugin_into(root.path(), &url).unwrap();
        assert_eq!(e2.resolved_sha.as_deref(), Some(sha1.as_str()));
        assert!(std::fs::read_to_string(&skill_md).unwrap().contains("v1"));

        // An explicit #sha pin overrides the lock.
        let e3 = install_plugin_into(root.path(), &format!("{url}#{sha2}")).unwrap();
        assert_eq!(e3.resolved_sha.as_deref(), Some(sha2.as_str()));
        assert!(std::fs::read_to_string(&skill_md).unwrap().contains("v2"));
        assert_eq!(e3.source_url, url, "pin must not leak into source_url");
    }

    #[test]
    fn git_pin_to_missing_sha_fails_install() {
        if !git_available() { return; }
        let root = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        git_skill_repo(repo.path(), "v1");
        let url = format!("file://{}", repo.path().display());
        let bogus = "0123456789abcdef0123456789abcdef01234567";
        let err = install_plugin_into(root.path(), &format!("{url}#{bogus}")).unwrap_err();
        assert!(err.to_string().contains("pinned commit not found"), "{err}");
    }

    #[test]
    fn git_update_dry_run_previews_then_apply_relocks() {
        if !git_available() { return; }
        let root = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let sha1 = git_skill_repo(repo.path(), "v1");
        let url = format!("file://{}", repo.path().display());
        let e1 = install_plugin_into(root.path(), &url).unwrap();
        let skill_md = root.path().join(".starriver").join("skills").join(format!("{}-gitskill", e1.name)).join("SKILL.md");

        // Upstream v2: modify SKILL.md and add a script.
        std::fs::write(repo.path().join("gitskill").join("SKILL.md"), "---\nname: gitskill\n---\nv2\n").unwrap();
        std::fs::create_dir_all(repo.path().join("gitskill").join("scripts")).unwrap();
        std::fs::write(repo.path().join("gitskill").join("scripts").join("run.sh"), "#!/bin/sh\n").unwrap();
        let run = |args: &[&str]| {
            let ok = Command::new("git").args(args).current_dir(repo.path()).status().unwrap().success();
            assert!(ok, "git {args:?} failed");
        };
        run(&["add", "."]);
        run(&["-c", "user.name=test", "-c", "user.email=test@example.com", "commit", "-q", "-m", "v2"]);
        let out = Command::new("git").args(["rev-parse", "HEAD"]).current_dir(repo.path()).output().unwrap();
        let sha2 = String::from_utf8(out.stdout).unwrap().trim().to_string();

        // Dry-run: summary + new SHA, but the old install stays untouched.
        let preview = update_plugin_into(root.path(), &e1.name, true).unwrap();
        assert_eq!(preview.old_sha.as_deref(), Some(sha1.as_str()));
        assert_eq!(preview.new_sha.as_deref(), Some(sha2.as_str()));
        assert!(preview.changes.iter().any(|c| c.kind == "modified" && c.path.ends_with("SKILL.md")));
        assert!(preview.changes.iter().any(|c| c.kind == "added" && c.path.ends_with("scripts/run.sh")));
        assert!(std::fs::read_to_string(&skill_md).unwrap().contains("v1"), "dry-run must not apply");
        let reg = PluginRegistry::with_path(plugins_file(root.path())).unwrap();
        assert_eq!(reg.get(&e1.name).unwrap().resolved_sha.as_deref(), Some(sha1.as_str()));

        // Apply: bits swapped, SHA re-locked.
        let applied = update_plugin_into(root.path(), &e1.name, false).unwrap();
        assert_eq!(applied.entry.resolved_sha.as_deref(), Some(sha2.as_str()));
        assert!(std::fs::read_to_string(&skill_md).unwrap().contains("v2"));
        assert!(skill_md.parent().unwrap().join("scripts").join("run.sh").exists());
        let reg = PluginRegistry::with_path(plugins_file(root.path())).unwrap();
        assert_eq!(reg.get(&e1.name).unwrap().resolved_sha.as_deref(), Some(sha2.as_str()));
    }

    #[test]
    fn local_update_diffs_and_removes_stale_skills() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("alpha")).unwrap();
        std::fs::write(src.path().join("alpha").join("SKILL.md"), "---\nname: alpha\n---\nv1\n").unwrap();
        std::fs::create_dir_all(src.path().join("beta")).unwrap();
        std::fs::write(src.path().join("beta").join("SKILL.md"), "---\nname: beta\n---\n").unwrap();
        let entry = install_plugin_into(root.path(), src.path().to_str().unwrap()).unwrap();
        assert_eq!(entry.skills.len(), 2);

        // Source evolves: alpha modified, beta removed.
        std::fs::write(src.path().join("alpha").join("SKILL.md"), "---\nname: alpha\n---\nv2\n").unwrap();
        std::fs::remove_dir_all(src.path().join("beta")).unwrap();

        let out = update_plugin_into(root.path(), &entry.name, false).unwrap();
        assert!(out.old_sha.is_none() && out.new_sha.is_none(), "local source has no SHA");
        assert!(out.changes.iter().any(|c| c.kind == "modified" && c.path.contains("alpha")));
        assert!(out.changes.iter().any(|c| c.kind == "removed" && c.path.contains("beta")));
        let sk = root.path().join(".starriver").join("skills");
        assert!(!sk.join(format!("{}-beta", entry.name)).exists(), "stale skill dir removed");
        assert!(std::fs::read_to_string(sk.join(format!("{}-alpha", entry.name)).join("SKILL.md")).unwrap().contains("v2"));
        assert_eq!(out.entry.skills, vec!["alpha"]);
    }

    /// Contract test against the first-party plugin repo when it is on this
    /// machine (skips elsewhere): the shipped videocut manifest must parse and
    /// pass the exact install-time validation (`net`/`localEngine`), and grant
    /// the bridge-local permissions WI-255 S2/S3 gate on.
    #[test]
    fn first_party_local_engine_manifest_passes_install_validation_when_present() {
        let Ok(path) = std::env::var("STARPLUGINS_VIDEOCUT_MANIFEST") else { return; };
        let text = std::fs::read_to_string(&path).unwrap();
        let manifest: PluginUiEntry = serde_json::from_str(&text).unwrap();
        if let Some(net) = &manifest.net {
            net.validate().unwrap();
        }
        let engine = manifest.local_engine.as_ref().expect("videocut declares localEngine");
        engine.validate().unwrap();
        assert_eq!(engine.port, 8765);
        assert_eq!(engine.health_path.as_deref(), Some("/api/health"));
        assert_eq!(engine.start_command.as_deref(), Some("videocut serve --port 8765"));
        for perm in ["engine:read", "engine:run", "shell:open"] {
            assert!(manifest.permissions.iter().any(|p| p == perm), "manifest lacks {perm}");
        }
    }
}
