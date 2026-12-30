use std::path::PathBuf;

use starriver_api_macro::api_method;

use crate::{types, HostRuntime};
use starriver_kernel::agent::AgentRegistry;

pub(crate) fn build_skill_md(
    name: &str,
    description: &str,
    command: Option<&str>,
    body: &str,
) -> Result<String, String> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "Invalid skill name '{name}': use letters, digits, '-' or '_'"
        ));
    }
    if body.trim().is_empty() {
        return Err("Skill body (instructions) cannot be empty".into());
    }
    let mut frontmatter = format!("---\nname: {name}\n");
    if !description.trim().is_empty() {
        frontmatter += &format!("description: {:?}\n", description.trim());
    }
    frontmatter += "version: \"0.1.0\"\n";
    if let Some(cmd) = command.map(str::trim).filter(|c| !c.is_empty()) {
        // Quoted like description — a command containing ": " or "#" used
        // to emit frontmatter serde_yaml rejects (skill lost on rescan).
        frontmatter += &format!("command: {:?}\n", cmd);
    }
    frontmatter += "---\n\n";
    Ok(format!("{frontmatter}{body}"))
}

pub(crate) fn set_always_on_in_skill_md(content: &str, always_on: bool) -> Option<String> {
    let rest = content.strip_prefix("---\n")?;
    let (fm, body) = rest.split_once("\n---")?;
    let mut lines: Vec<&str> = fm.lines().collect();
    let flag = if always_on {
        "always-on: true"
    } else {
        "always-on: false"
    };
    if let Some(pos) = lines
        .iter()
        .position(|l| l.trim_start().starts_with("always-on:"))
    {
        lines[pos] = flag;
    } else {
        lines.insert(0, flag);
    }
    Some(format!("---\n{}\n---{}", lines.join("\n"), body))
}

/// WI-268: convert a persisted plugin entry to the wire types (shared by the
/// install preview; the other paths keep their inline conversions).
fn plugin_entry_types(entry: crate::plugin::PluginEntry) -> types::PluginEntry {
    types::PluginEntry {
        name: entry.name,
        description: entry.description,
        version: entry.version,
        skills: entry.skills,
        ui: entry.ui.map(|ui| types::PluginUiEntry {
            entry: ui.entry,
            tabs: ui
                .tabs
                .into_iter()
                .map(|t| types::PluginUiTab { id: t.id, title: t.title, titles: t.titles })
                .collect(),
            permissions: ui.permissions,
            theme: ui.theme,
            icon: ui.icon,
            background: ui.background,
            max_permission_preset: ui.max_permission_preset,
            net: ui.net.map(|net| types::PluginNetEntry { allow: net.allow }),
            local_engine: ui.local_engine.map(|e| types::LocalEngineEntry {
                port: e.port,
                health_path: e.health_path,
                start_command: e.start_command,
            }),
            signature: ui.signature,
        }),
        source_url: entry.source_url,
        resolved_sha: entry.resolved_sha,
        source_subdir: entry.source_subdir,
        installed_at: entry.installed_at,
        signature_status: entry.signature_status,
        content_fingerprint: entry.content_fingerprint,
    }
}

impl HostRuntime {
    pub fn list_skills(&self) -> Vec<types::SkillInfo> {
        self.skill_runtime.list_skills()
    }

    // ── WI-115: hooks script store (protocol/GUI management surface) ──

    pub fn list_hooks(&self) -> Vec<crate::hooks::HookScriptInfo> {
        crate::hooks::list_hook_scripts()
    }

    pub fn read_hook(&self, event: String, name: String) -> anyhow::Result<String> {
        crate::hooks::read_hook_script(&event, &name)
    }

    pub fn write_hook(&self, event: String, name: String, content: String) -> anyhow::Result<()> {
        crate::hooks::write_hook_script(&event, &name, &content)
    }

    pub fn delete_hook(&self, event: String, name: String) -> anyhow::Result<()> {
        crate::hooks::delete_hook_script(&event, &name)
    }

    pub fn scan_skills(&self) -> Vec<types::SkillInfo> {
        self.skill_runtime.scan_default_dirs();
        self.skill_runtime.list_skills()
    }

    pub fn create_skill(
        &self,
        name: String,
        description: String,
        command: Option<String>,
        body: String,
    ) -> anyhow::Result<Vec<types::SkillInfo>> {
        let content = build_skill_md(&name, &description, command.as_deref(), &body)
            .map_err(|e| anyhow::anyhow!(e))?;
        let home = std::env::var("HOME").map_err(|_| anyhow::anyhow!("HOME not set"))?;
        let dir = PathBuf::from(home)
            .join(".starriver")
            .join("skills")
            .join(&name);
        std::fs::create_dir_all(&dir).map_err(|e| anyhow::anyhow!("create skill dir: {e}"))?;
        std::fs::write(dir.join("SKILL.md"), content)
            .map_err(|e| anyhow::anyhow!("write SKILL.md: {e}"))?;
        self.skill_runtime.scan_default_dirs();
        Ok(self.skill_runtime.list_skills())
    }

    pub fn update_skill(
        &self,
        name: String,
        description: String,
        command: Option<String>,
        body: String,
    ) -> anyhow::Result<Vec<types::SkillInfo>> {
        let content = build_skill_md(&name, &description, command.as_deref(), &body)
            .map_err(|e| anyhow::anyhow!(e))?;
        let home = std::env::var("HOME").map_err(|_| anyhow::anyhow!("HOME not set"))?;
        let dir = PathBuf::from(home)
            .join(".starriver")
            .join("skills")
            .join(&name);
        if !dir.exists() {
            return Err(anyhow::anyhow!("skill not found: {name}"));
        }
        std::fs::write(dir.join("SKILL.md"), content)
            .map_err(|e| anyhow::anyhow!("write SKILL.md: {e}"))?;
        self.skill_runtime.scan_default_dirs();
        Ok(self.skill_runtime.list_skills())
    }

    #[api_method(
        "skills.delete",
        permissions = ["skills:write"],
        result = "crate::protocol_json::skill_info_list"
    )]
    pub fn delete_skill(&self, name: String) -> anyhow::Result<Vec<types::SkillInfo>> {
        // The name is a path component under the skills root — reject
        // traversal instead of remove_dir_all'ing outside it.
        let valid = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        anyhow::ensure!(valid, "skill name must be [A-Za-z0-9_-]");
        let home = std::env::var("HOME").map_err(|_| anyhow::anyhow!("HOME not set"))?;
        let dir = PathBuf::from(home)
            .join(".starriver")
            .join("skills")
            .join(&name);
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(|e| anyhow::anyhow!("delete skill: {e}"))?;
        }
        self.skill_runtime.scan_default_dirs();
        Ok(self.skill_runtime.list_skills())
    }

    pub fn set_skill_always_on(
        &self,
        name: String,
        always_on: bool,
    ) -> anyhow::Result<Vec<types::SkillInfo>> {
        // Same traversal guard as create/update/delete: the name is a path
        // component under the skills root.
        let valid = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        anyhow::ensure!(valid, "skill name must be [A-Za-z0-9_-]");
        let home = std::env::var("HOME").map_err(|_| anyhow::anyhow!("HOME not set"))?;
        let dir = PathBuf::from(home)
            .join(".starriver")
            .join("skills")
            .join(&name);
        let path = dir.join("SKILL.md");
        let content =
            std::fs::read_to_string(&path).map_err(|e| anyhow::anyhow!("read SKILL.md: {e}"))?;
        let updated = set_always_on_in_skill_md(&content, always_on)
            .ok_or_else(|| anyhow::anyhow!("invalid SKILL.md frontmatter"))?;
        std::fs::write(&path, updated).map_err(|e| anyhow::anyhow!("write SKILL.md: {e}"))?;
        self.skill_runtime.scan_default_dirs();
        let handle = self.runtime_handle.clone();
        let inner = self.inner.clone();
        let sk = name.clone();
        handle.spawn(async move {
            if let Some(runtime) = inner.lock().await.as_ref() {
                let _ = runtime
                    .host_store
                    .record_skill_usage(None, None, &sk, None, "always-on");
            }
        });
        // The always-on set feeds the kernel's skills resident, which
        // re-reads it on every assembly — nothing to invalidate beyond the
        // rescan above.
        Ok(self.skill_runtime.list_skills())
    }

    pub fn compact_session(
        &self,
        session_id: String,
        keep_recent: Option<u32>,
    ) -> anyhow::Result<types::CompactResult> {
        // A2a closeout: manual compaction runs through the kernel agent
        // (summarization + surface replace) — the legacy message-table trim
        // retired with the store. Cold sessions compact automatically at
        // their next turn boundary.
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        let (before, after) = handle.block_on(async {
            let l = inner.lock().await;
            let runtime = l
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("runtime not initialized"))?;
            let agent = runtime
                .agent
                .registry()
                .get(&starriver_kernel::session::SessionId(session_id.clone()))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "session is not running; compaction happens automatically at turn boundaries"
                    )
                })?;
            // The live settings document is authoritative (hot-seam: a
            // write takes effect on the next execute even when save() to
            // disk failed) — re-reading settings.yaml from disk ignores
            // hot updates and silently defaults on a corrupt file.
            let window = self
                .settings
                .read()
                .unwrap()
                .agent
                .context_window
                .unwrap_or(65_536);
            // `keepRecent` (protocol session.compact / UI /compact N) caps
            // the verbatim tail — honor it instead of silently running a
            // full-threshold compaction.
            match keep_recent {
                Some(n) => agent.force_compact_keep_recent(None, window, n).await,
                None => agent.force_compact(None, window).await,
            }
                .ok_or_else(|| anyhow::anyhow!("compaction did not run (session too small or summarize failed)"))
        })?;
        Ok(types::CompactResult {
            before: before as u32,
            after: after as u32,
        })
    }

    pub fn list_skill_usage(&self, limit: Option<u32>) -> Vec<types::SkillUsageRecord> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        let limit_val = limit.unwrap_or(100) as usize;
        handle
            .block_on(async {
                let l = inner.lock().await;
                match l.as_ref() {
                    Some(runtime) => runtime.host_store.list_skill_usage(limit_val),
                    None => vec![],
                }
            })
            .into_iter()
            .map(|r| types::SkillUsageRecord {
                session_id: r.session_id,
                project_id: r.project_id,
                skill: r.skill,
                version: r.version,
                mode: r.mode,
                ts: r.ts,
            })
            .collect()
    }

    pub fn list_plugins(&self) -> Vec<types::PluginEntry> {
        crate::plugin::PluginRegistry::new()
            .map(|reg| {
                reg.list()
                    .iter()
                    .map(|p| types::PluginEntry {
                        name: p.name.clone(),
                        description: p.description.clone(),
                        version: p.version.clone(),
                        skills: p.skills.clone(),
                        ui: p.ui.clone().map(|ui| types::PluginUiEntry {
                            entry: ui.entry,
                            tabs: ui
                                .tabs
                                .into_iter()
                                .map(|t| types::PluginUiTab {
                                    id: t.id,
                                    title: t.title,
                                    titles: t.titles,
                                })
                                .collect(),
                            permissions: ui.permissions,
                            theme: ui.theme,
                            icon: ui.icon,
                            background: ui.background,
                            max_permission_preset: ui.max_permission_preset,
                            signature: ui.signature,
                            net: ui.net.map(|net| types::PluginNetEntry { allow: net.allow }),
                            local_engine: ui.local_engine.map(|e| types::LocalEngineEntry {
                                port: e.port,
                                health_path: e.health_path,
                                start_command: e.start_command,
                            }),
                        }),
                        source_url: p.source_url.clone(),
                        resolved_sha: p.resolved_sha.clone(),
                        source_subdir: p.source_subdir.clone(),
                        installed_at: p.installed_at.clone(),
                        signature_status: p.signature_status.clone(),
                        content_fingerprint: p.content_fingerprint.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn install_plugin(&self, source_url: String) -> anyhow::Result<types::PluginEntry> {
        let entry = crate::plugin::install_plugin(&source_url).map_err(|e| anyhow::anyhow!(e))?;
        self.skill_runtime.scan_default_dirs();
        Ok(types::PluginEntry {
            name: entry.name,
            description: entry.description,
            version: entry.version,
            skills: entry.skills,
            ui: entry.ui.map(|ui| types::PluginUiEntry {
                entry: ui.entry,
                tabs: ui
                    .tabs
                    .into_iter()
                    .map(|t| types::PluginUiTab {
                        id: t.id,
                        title: t.title,
                        titles: t.titles,
                    })
                    .collect(),
                permissions: ui.permissions,
                theme: ui.theme,
                icon: ui.icon,
                background: ui.background,
                max_permission_preset: ui.max_permission_preset,
                signature: ui.signature,
                net: ui.net.map(|net| types::PluginNetEntry { allow: net.allow }),
                local_engine: ui.local_engine.map(|e| types::LocalEngineEntry {
                    port: e.port,
                    health_path: e.health_path,
                    start_command: e.start_command,
                }),
            }),
            source_url: entry.source_url,
            resolved_sha: entry.resolved_sha,
            source_subdir: entry.source_subdir,
            installed_at: entry.installed_at,
            signature_status: entry.signature_status,
            content_fingerprint: entry.content_fingerprint,
        })
    }

    /// WI-268: install preview (dry-run) — resolve + assess the manifest
    /// signature without writing anything; the confirm dialog shows the status.
    pub fn install_plugin_preview(&self, source_url: String) -> anyhow::Result<types::PluginEntry> {
        let entry = crate::plugin::preview_plugin(&source_url)?;
        Ok(plugin_entry_types(entry))
    }

    /// WI-272: install the `subdir` of a source (git repo root → `<repo>/<subdir>`);
    /// `None` = whole source. The host validates the subdir (`is_safe_relative`)
    /// and records it so `update_plugin` keeps resolving the same subdirectory.
    pub fn install_plugin_from(&self, source_url: String, subdir: Option<String>) -> anyhow::Result<types::PluginEntry> {
        let entry = crate::plugin::install_plugin_from(&crate::plugin::home_dir(), &source_url, subdir.as_deref())?;
        self.skill_runtime.scan_default_dirs();
        Ok(plugin_entry_types(entry))
    }

    /// WI-272: rooted-subdir install preview (dry-run) — same resolution +
    /// signature assessment as `install_plugin_from`, nothing written.
    pub fn install_plugin_preview_from(&self, source_url: String, subdir: Option<String>) -> anyhow::Result<types::PluginEntry> {
        let entry = crate::plugin::preview_plugin_from(&crate::plugin::home_dir(), &source_url, subdir.as_deref())?;
        Ok(plugin_entry_types(entry))
    }

    /// WI-268: list the user's trusted plugin signing keys.
    pub fn plugin_trust_list(&self) -> Vec<crate::plugin_trust::TrustedKey> {
        crate::plugin_trust::TrustStore::load().list().to_vec()
    }

    /// WI-268: import a trusted signing key (validated; idempotent by key bytes).
    pub fn plugin_trust_add(&self, public_key: String, label: Option<String>) -> anyhow::Result<Vec<crate::plugin_trust::TrustedKey>> {
        crate::plugin_trust::TrustStore::load().add(&public_key, label)
    }

    /// WI-268: remove a trusted signing key.
    pub fn plugin_trust_remove(&self, public_key: String) -> anyhow::Result<Vec<crate::plugin_trust::TrustedKey>> {
        crate::plugin_trust::TrustStore::load().remove(&public_key)
    }

    pub fn uninstall_plugin(&self, name: String) -> anyhow::Result<Vec<types::PluginEntry>> {
        crate::plugin::uninstall_plugin(&name).map_err(|e| anyhow::anyhow!(e))?;
        // WI-258: drop the plugin's host-managed widget state. Fail-soft — a
        // cleanup error must not block the uninstall (files are already gone).
        {
            let inner = self.inner.blocking_lock();
            if let Some(inner) = inner.as_ref() {
                if let Err(e) = inner.host_store.widget_state_delete_for_plugin(&name) {
                    tracing::warn!(plugin = %name, error = %e, "widget state cleanup failed on uninstall");
                }
            }
        }
        self.skill_runtime.scan_default_dirs();
        Ok(self.list_plugins())
    }

    /// WI-261: update an installed plugin from its recorded source. `dry_run`
    /// previews the change summary without touching the install; applying
    /// re-locks the SHA and rescans skills. Widget state is preserved.
    pub fn update_plugin(&self, name: String, dry_run: bool) -> anyhow::Result<types::PluginUpdateOutcome> {
        let out = crate::plugin::update_plugin(&name, dry_run)?;
        if !dry_run {
            self.skill_runtime.scan_default_dirs();
        }
        let e = out.entry;
        Ok(types::PluginUpdateOutcome {
            plugin: types::PluginEntry {
                name: e.name,
                description: e.description,
                version: e.version,
                skills: e.skills,
                ui: e.ui.map(|ui| types::PluginUiEntry {
                    entry: ui.entry,
                    tabs: ui
                        .tabs
                        .into_iter()
                        .map(|t| types::PluginUiTab {
                            id: t.id,
                            title: t.title,
                            titles: t.titles,
                        })
                        .collect(),
                    permissions: ui.permissions,
                    theme: ui.theme,
                    icon: ui.icon,
                    background: ui.background,
                    max_permission_preset: ui.max_permission_preset,
                    signature: ui.signature,
                    net: ui.net.map(|net| types::PluginNetEntry { allow: net.allow }),
                    local_engine: ui.local_engine.map(|le| types::LocalEngineEntry {
                        port: le.port,
                        health_path: le.health_path,
                        start_command: le.start_command,
                    }),
                }),
                source_url: e.source_url,
                resolved_sha: e.resolved_sha,
                source_subdir: e.source_subdir,
                installed_at: e.installed_at,
                signature_status: e.signature_status,
                content_fingerprint: e.content_fingerprint,
            },
            old_sha: out.old_sha,
            new_sha: out.new_sha,
            changes: out
                .changes
                .into_iter()
                .map(|c| types::PluginFileChange { path: c.path, kind: c.kind })
                .collect(),
        })
    }

    // ── WI-264: plugin marketplaces ──

    pub fn marketplace_add(&self, url: String) -> anyhow::Result<crate::plugin_market::MarketplaceListing> {
        crate::plugin_market::marketplace_add(&url)
    }

    /// WI-269: refresh one marketplace's cached index (HEAD); fail-soft offline.
    pub fn marketplace_refresh(&self, name: String) -> anyhow::Result<crate::plugin_market::MarketplaceListing> {
        crate::plugin_market::marketplace_refresh(&name)
    }

    pub fn marketplace_list(&self) -> anyhow::Result<Vec<crate::plugin_market::MarketplaceListing>> {
        crate::plugin_market::marketplace_list()
    }

    pub fn marketplace_remove(&self, name: String) -> anyhow::Result<Vec<crate::plugin_market::MarketplaceListing>> {
        crate::plugin_market::marketplace_remove(&name)
    }

    /// Installs through the regular plugin path (SHA-locked); rescans skills like `install_plugin`.
    pub fn marketplace_install(&self, marketplace: String, plugin: String) -> anyhow::Result<types::PluginEntry> {
        let entry = crate::plugin_market::marketplace_install(&marketplace, &plugin)?;
        self.skill_runtime.scan_default_dirs();
        Ok(types::PluginEntry {
            name: entry.name,
            description: entry.description,
            version: entry.version,
            skills: entry.skills,
            ui: entry.ui.map(|ui| types::PluginUiEntry {
                entry: ui.entry,
                tabs: ui
                    .tabs
                    .into_iter()
                    .map(|t| types::PluginUiTab {
                        id: t.id,
                        title: t.title,
                        titles: t.titles,
                    })
                    .collect(),
                permissions: ui.permissions,
                theme: ui.theme,
                icon: ui.icon,
                background: ui.background,
                max_permission_preset: ui.max_permission_preset,
                signature: ui.signature,
                net: ui.net.map(|net| types::PluginNetEntry { allow: net.allow }),
                local_engine: ui.local_engine.map(|e| types::LocalEngineEntry {
                    port: e.port,
                    health_path: e.health_path,
                    start_command: e.start_command,
                }),
            }),
            source_url: entry.source_url,
            resolved_sha: entry.resolved_sha,
            source_subdir: entry.source_subdir,
            installed_at: entry.installed_at,
            signature_status: entry.signature_status,
            content_fingerprint: entry.content_fingerprint,
        })
    }
}
