//! Host-owned session metadata store: an authoritative workspace registry and
//! a fail-soft projection cache folded from session log events.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use cordis_rslite::EffectHandle;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use starriver_kernel::json::JsonValue;
use starriver_kernel::session::SessionEventOccurred;

/// One workspace row: stable id over a canonical directory path plus the
/// manually ordered session account (`WorkspaceView`).
#[derive(Debug, Clone)]
pub struct WorkspaceView {
    pub id: String,
    pub path: String,
    pub title: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// Pin stamp (ms epoch): Some = pinned, newer pins sort first; None =
    /// unpinned (legacy created_at order). WI: workspace pin-to-top.
    pub pinned_at: Option<i64>,
    pub session_ids: Vec<String>,
}

/// One projection-cache row folded from session log events. The cache is a
/// fail-soft read model: rows can be rebuilt from the log, so write failures
/// are warnings, never errors.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjcacheRow {
    pub session_id: String,
    pub title: Option<String>,
    pub title_source: Option<String>,
    pub workspace_id: Option<String>,
    pub archived_at: Option<i64>,
    pub message_count: u32,
    /// Agent the session started with (write-once stamp; None = legacy row).
    pub agent: Option<String>,
    /// Session origin marker (`"scheduled"` for scheduled-task runs; None =
    /// plain conversation). Drives the sidebar Tasks → Scheduled runs grouping.
    pub origin: Option<String>,
}

/// Host-owned session metadata store: workspace registry (authoritative) +
/// projection cache (fail-soft). Owns `<db>.host.db` with its own single
/// connection; the kernel persistence coordinator never touches this file.
pub struct HostStore {
    db: Arc<Mutex<Connection>>,
    _listener: EffectHandle,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Additive column migration tolerant of concurrent openers (BUG-P3):
/// daemon + TUI can both observe the column missing and both issue the
/// ALTER; the loser's "duplicate column name" is benign and ignored.
/// Table/column names are internal constants, never user input.
fn add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    decl: &str,
) -> anyhow::Result<()> {
    let has = conn
        .prepare(&format!(
            "SELECT 1 FROM pragma_table_info('{table}') WHERE name = '{column}'"
        ))?
        .exists([])?;
    if has {
        return Ok(());
    }
    match conn.execute(
        &format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"),
        [],
    ) {
        Ok(_) => Ok(()),
        Err(e) if e.to_string().contains("duplicate column name") => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// WI-258: per-value cap (serialized JSON UTF-8 bytes) for widget state.
pub const WIDGET_STATE_VALUE_MAX: usize = 64 * 1024;
/// WI-258: per-plugin total cap (sum of value_json bytes) for widget state.
pub const WIDGET_STATE_PLUGIN_MAX: usize = 1024 * 1024;

/// WI-258: store-level widget state errors. Quota variants carry the numbers
/// the protocol surfaces; `Sqlite` wraps infrastructure failures.
#[derive(Debug)]
pub enum WidgetStateStoreError {
    ValueTooLarge(usize),
    Quota { used: usize, limit: usize },
    Sqlite(String),
}

impl std::fmt::Display for WidgetStateStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ValueTooLarge(bytes) => write!(f, "value too large ({bytes} bytes)"),
            Self::Quota { used, limit } => write!(f, "plugin state quota exceeded ({used}/{limit})"),
            Self::Sqlite(e) => f.write_str(e),
        }
    }
}

impl From<rusqlite::Error> for WidgetStateStoreError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e.to_string())
    }
}

/// WI-258: list-row metadata (no value payload — keeps responses small).
#[derive(Debug, Clone)]
pub struct WidgetStateKeyInfo {
    pub key: String,
    pub surface: String,
    pub session_id: String,
    pub bytes: usize,
    pub updated_at: i64,
}

impl HostStore {
    /// Open (or create) the host store and register the bus projection
    /// listener for `session/event` occurrences.
    pub fn open(path: PathBuf, bus: cordis_rslite::EventBus) -> anyhow::Result<Arc<Self>> {
        // Fresh-install boot: the default db lives at `~/.starriver/…`, which
        // does not exist on a brand-new machine, and sqlite never creates
        // parent directories. Best-effort so open still surfaces real fs errors.
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let init = || -> anyhow::Result<Connection> {
        let db = Connection::open(&path)?;
        db.execute_batch(
            "PRAGMA busy_timeout = 5000;
             -- busy_timeout FIRST: it is per-connection and must be active
             -- before journal_mode=WAL / CREATE TABLE take write locks, so
             -- concurrent opens of a legacy DB wait for the lock instead of
             -- failing 'database is locked' (BUG-P3).
             PRAGMA journal_mode = WAL;
             -- WAL + NORMAL: consistent, and commits stop fsync-per-write
             -- (durability window widens to checkpoint intervals only).
             PRAGMA synchronous = NORMAL;
             -- Members cascade on group delete; do not rely on the
             -- SQLITE_DEFAULT_FOREIGN_KEYS build default.
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS workspaces (
               id         TEXT PRIMARY KEY,
               path       TEXT NOT NULL UNIQUE,
               title      TEXT NOT NULL,
               created_at INTEGER NOT NULL,
               updated_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS workspace_members (
               workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
               session_id   TEXT PRIMARY KEY,
               position     INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS skill_usage (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id  TEXT,
                project_id  TEXT,
                skill       TEXT NOT NULL,
                version     TEXT,
                mode        TEXT NOT NULL,
                ts          INTEGER NOT NULL
            );
             CREATE TABLE IF NOT EXISTS session_projcache (
               session_id    TEXT PRIMARY KEY,
               title         TEXT,
               title_source  TEXT,
               workspace_id  TEXT,
               archived_at   INTEGER,
               message_count INTEGER NOT NULL DEFAULT 0,
               seq_watermark INTEGER NOT NULL DEFAULT 0,
               agent         TEXT,
               origin        TEXT
             );
             -- WI-258: host-managed plugin widget state (opaque-origin iframes
             -- have no localStorage). Scope = (plugin, surface, session_id, key);
             -- surface '' = plugin-global, session_id '' = tab/plugin-level.
             CREATE TABLE IF NOT EXISTS widget_state (
               plugin     TEXT NOT NULL,
               surface    TEXT NOT NULL DEFAULT '',
               session_id TEXT NOT NULL DEFAULT '',
               key        TEXT NOT NULL,
               value_json TEXT NOT NULL,
               updated_at INTEGER NOT NULL,
               PRIMARY KEY (plugin, surface, session_id, key)
             );",
        )?;
        // Additive migration for DBs created before the per-session execution
        // mode: ALTER on open (idempotent, concurrent-open safe — BUG-P3).
        {
            let conn = Connection::open(&path)?;
            // BUG-P3: busy_timeout is per-connection (not sticky like WAL), so
            // this migration connection must set it too. Without it, concurrent
            // opens of a legacy DB race on ALTER TABLE and fail immediately with
            // "database is locked" instead of waiting for the write lock.
            conn.execute_batch("PRAGMA busy_timeout = 5000;")?;
            add_column_if_missing(&conn, "session_projcache", "execution_mode", "TEXT")?;
            add_column_if_missing(&conn, "session_projcache", "agent", "TEXT")?;
            // WI-152: scheduled-run origin stamp (Tasks → Scheduled runs grouping).
            add_column_if_missing(&conn, "session_projcache", "origin", "TEXT")?;
            // Workspace pin-to-top: NULL = unpinned; a pin stamps ms epoch so
            // the pinned group sorts newest-pin-first without a second column.
            add_column_if_missing(&conn, "workspaces", "pinned_at", "INTEGER")?;
        }
        Ok(db)
        };
        // BUG-P3: schema init + migration are idempotent, but simultaneous
        // opens of a legacy DB can hit a transient "database is locked" that
        // busy_timeout does not retry (WAL journal-mode conversion / snapshot
        // races). Retry with backoff so concurrent opens converge instead of
        // failing the boot.
        let db = {
            let mut attempt: u64 = 0;
            loop {
                match init() {
                    Ok(db) => break db,
                    Err(e) if attempt < 40 && e.to_string().contains("database is locked") => {
                        attempt += 1;
                        std::thread::sleep(std::time::Duration::from_millis(10 * attempt));
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        let db = Arc::new(Mutex::new(db));

        let projection_db = Arc::clone(&db);
        let handle = bus.on_sync::<SessionEventOccurred, _>(move |occurred| {
            // Streaming deltas match no projection arm below, yet one turn
            // emits tens of thousands of them (2026-09-02 game002: 41,686 in
            // a 12-minute turn). Skipping them entirely avoids one autocommit
            // UPDATE per token on the agent's streaming thread. The watermark
            // only guards bump_message_count idempotency, and the next
            // non-chunk event re-advances it past the skipped seqs.
            if occurred.event.event_type.as_str() == "assistant/chunk" {
                return Ok(cordis_rslite::Value::new(()));
            }
            let session_id = occurred.session.id.0.clone();
            let seq = occurred.event.seq;
            let event_type = occurred.event.event_type.clone();
            let data = occurred.event.data.clone();
            let conn = projection_db.lock().expect("host store poisoned");
            let result = (|| -> Result<(), rusqlite::Error> {
                match event_type.as_str() {
                    "session/title" => {
                        let title = data
                            .get("title")
                            .and_then(JsonValue::as_str)
                            .map(String::from);
                        let source = data
                            .get("source")
                            .and_then(JsonValue::as_str)
                            .map(String::from);
                        upsert_title(&conn, &session_id, title, source)?;
                    }
                    "session/archived" => {
                        let archived = data
                            .get("archived")
                            .and_then(JsonValue::as_bool)
                            .unwrap_or(false);
                        upsert_archived(&conn, &session_id, archived)?;
                    }
                    "assistant/message" => {
                        bump_message_count(&conn, &session_id, seq)?;
                    }
                    _ => {}
                }
                advance_watermark(&conn, &session_id, seq)
            })();
            if let Err(error) = result {
                // Fail-soft: the projection is rebuildable from the log.
                tracing::warn!(
                    session = %session_id,
                    error = %error,
                    "host projection write failed"
                );
            }
            Ok(cordis_rslite::Value::new(()))
        });
        handle.forget();

        Ok(Arc::new(Self {
            db,
            _listener: EffectHandle::none(),
        }))
    }

    // ── workspace registry (authoritative) ──

    /// Sidebar-reserved group names: the synthetic Ungrouped / Tasks buckets
    /// own these labels, so workspaces and session titles may not claim them —
    /// a collision would render two identically-named rows.
    pub fn is_reserved_group_name(title: &str) -> bool {
        let t = title.trim();
        t.eq_ignore_ascii_case("ungrouped") || t.eq_ignore_ascii_case("tasks")
    }

    /// Idempotently resolve a workspace over an existing directory. Returns
    /// `(workspace_id, created)`. A missing or non-directory path fails;
    /// re-resolving an existing workspace returns it untouched (regrouping
    /// semantics — id == canonical path). A NEW workspace whose basename is a
    /// reserved sidebar name is rejected.
    pub fn resolve_workspace(&self, path: &str) -> Result<(String, bool), String> {
        let canonical = std::fs::canonicalize(path)
            .map_err(|_| "workspace path must be an existing directory".to_string())?;
        let canonical = canonical.to_string_lossy().into_owned();
        if !std::path::Path::new(&canonical).is_dir() {
            return Err("workspace path must be an existing directory".into());
        }
        let title = std::path::Path::new(&canonical)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&canonical)
            .to_string();
        let now = now_ms();
        let conn = self.db.lock().expect("host store poisoned");
        let exists: bool = conn
            .query_row(
                "SELECT 1 FROM workspaces WHERE id = ?1",
                [&canonical],
                |_| Ok(true),
            )
            .unwrap_or(false);
        if exists {
            return Ok((canonical, false));
        }
        if Self::is_reserved_group_name(&title) {
            return Err(format!(
                "`{title}` is a reserved sidebar name — rename the directory or pick another path"
            ));
        }
        conn.execute(
            "INSERT INTO workspaces (id, path, title, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?4)",
            rusqlite::params![canonical, canonical, title, now],
        )
        .map_err(|e| e.to_string())?;
        Ok((canonical, true))
    }

    pub fn rename_workspace(&self, id: &str, title: &str) -> Result<(), String> {
        let title = title.trim();
        if title.is_empty() {
            return Err("workspace title must be non-empty".into());
        }
        if Self::is_reserved_group_name(title) {
            return Err(format!("`{title}` is a reserved sidebar name"));
        }
        let conn = self.db.lock().expect("host store poisoned");
        let updated = conn
            .execute(
                "UPDATE workspaces SET title = ?2, updated_at = ?3 WHERE id = ?1",
                rusqlite::params![id, title, now_ms()],
            )
            .map_err(|e| e.to_string())?;
        if updated == 0 {
            return Err("workspace not found".into());
        }
        Ok(())
    }

    /// Pin/unpin a workspace (sidebar pin-to-top). Pinning stamps `pinned_at`
    /// with a strictly monotonic ms stamp so the pinned group sorts
    /// newest-pin-first; unpinning clears it back to the legacy created_at
    /// order.
    pub fn set_workspace_pinned(&self, id: &str, pinned: bool) -> Result<(), String> {
        let conn = self.db.lock().expect("host store poisoned");
        let now = now_ms();
        // BUG-P1: raw now_ms() ties (two pins in the same millisecond) or
        // goes backwards (NTP step), and the created_at tiebreak then sinks
        // a fresh re-pin below older pins. Outrank every incumbent stamp so
        // "newest pin on top" holds regardless of the wall clock. The MAX is
        // folded into the UPDATE itself: one atomic statement, so even two
        // processes pinning the same db concurrently cannot share a stamp.
        // typeof guard: a corrupt TEXT stamp must not poison MAX (BUG-P2).
        let sql = if pinned {
            "UPDATE workspaces
             SET pinned_at = MAX(?2, (SELECT COALESCE(MAX(pinned_at), 0) + 1
                                      FROM workspaces
                                      WHERE typeof(pinned_at) = 'integer')),
                 updated_at = ?3
             WHERE id = ?1"
        } else {
            "UPDATE workspaces SET pinned_at = NULL, updated_at = ?3 WHERE id = ?1"
        };
        let updated = conn
            .execute(sql, rusqlite::params![id, now, now])
            .map_err(|e| e.to_string())?;
        if updated == 0 {
            return Err("workspace not found".into());
        }
        Ok(())
    }

    pub fn delete_workspace(&self, id: &str) -> Result<(), String> {
        let conn = self.db.lock().expect("host store poisoned");
        conn.execute("DELETE FROM workspaces WHERE id = ?1", [id])
            .map_err(|e| e.to_string())?;
        // Sessions survive the delete. Their projcache workspace_id is kept as
        // a stale marker: workspace_id IS NULL means a Chat conversation (which
        // is never attached), while a stale id keeps the orphaned Coding
        // session out of Chat and under Coding's Ungrouped. Re-resolving the
        // same directory reuses the id (id == canonical path), which re-groups
        // the survivors automatically. The membership rows themselves go away
        // with the ON DELETE CASCADE.
        Ok(())
    }

    pub fn list_workspaces(&self) -> Vec<WorkspaceView> {
        let conn = self.db.lock().expect("host store poisoned");
        let mut stmt = conn
            .prepare(
                "SELECT w.id, w.path, w.title, w.created_at, w.updated_at,
                        m.session_id, w.pinned_at
                 FROM workspaces w
                 LEFT JOIN workspace_members m ON m.workspace_id = w.id
                 ORDER BY (typeof(w.pinned_at) <> 'integer'), w.pinned_at DESC, w.created_at, m.position",
            )
            .expect("prepare workspaces");
        let rows = stmt
            .query_map([], |row| {
                // BUG-P2: a corrupt non-integer pinned_at must degrade to
                // "unpinned", not error the row out of existence —
                // rows.flatten() below would silently hide the workspace.
                let pinned_at = match row.get::<_, rusqlite::types::Value>(6)? {
                    rusqlite::types::Value::Integer(v) => Some(v),
                    rusqlite::types::Value::Text(s) => s.parse::<i64>().ok(),
                    _ => None,
                };
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    pinned_at,
                ))
            })
            .expect("query workspaces");
        let mut by_id: Vec<(WorkspaceView, Vec<String>)> = Vec::new();
        for row in rows.flatten() {
            let (id, path, title, created_at, updated_at, session_id, pinned_at) = row;
            if let Some(entry) = by_id.iter_mut().find(|(w, _)| w.id == id) {
                if let Some(session_id) = session_id {
                    entry.1.push(session_id);
                }
            } else {
                by_id.push((
                    WorkspaceView {
                        id: id.clone(),
                        path,
                        title,
                        created_at,
                        updated_at,
                        pinned_at,
                        session_ids: Vec::new(),
                    },
                    session_id.into_iter().collect(),
                ));
            }
        }
        by_id
            .into_iter()
            .map(|(mut workspace, session_ids)| {
                workspace.session_ids = session_ids;
                workspace
            })
            .collect()
    }

    /// Attach a session to a workspace, prepending it to the manual order.
    pub fn attach_session(&self, workspace_id: &str, session_id: &str) -> Result<(), String> {
        let conn = self.db.lock().expect("host store poisoned");
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM workspace_members WHERE session_id = ?1",
            [session_id],
        )
        .map_err(|e| e.to_string())?;
        // BUG-62: the move must carry the projcache row with the member row
        // (attach/detach already maintain it), or the workspace lists and
        // the session projection disagree about where the session lives.
        tx.execute(
            "INSERT INTO session_projcache (session_id, workspace_id)
             VALUES (?1, ?2)
             ON CONFLICT(session_id) DO UPDATE SET workspace_id = excluded.workspace_id",
            rusqlite::params![session_id, workspace_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE workspace_members SET position = position + 1 WHERE workspace_id = ?1",
            [workspace_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO workspace_members (workspace_id, session_id, position)
             VALUES (?1, ?2, 0)",
            rusqlite::params![workspace_id, session_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE session_projcache SET workspace_id = ?1 WHERE session_id = ?2",
            rusqlite::params![workspace_id, session_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT OR IGNORE INTO session_projcache (session_id, workspace_id)
             VALUES (?1, ?2)",
            rusqlite::params![session_id, workspace_id],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    }

    /// Resolve the workspace for `path` and attach the session to it. A
    /// directory named like a sidebar group ("Ungrouped"/"Tasks") is never
    /// auto-registered — the synthetic buckets own those labels, so the run
    /// proceeds and the session stays in the synthetic Ungrouped bucket.
    pub fn attach_by_path(&self, path: &str, session_id: &str) -> Result<(), String> {
        let reserved = std::path::Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .map(Self::is_reserved_group_name)
            .unwrap_or(false);
        if reserved {
            return Ok(());
        }
        let (workspace_id, _) = self.resolve_workspace(path)?;
        self.attach_session(&workspace_id, session_id)
    }

    /// Stamp a fresh session's execution mode (binding: chosen at creation,
    /// locked for the session's life). Write-once — a later stamp for the same
    /// session is ignored, so the first execute fixes the mode.
    pub fn stamp_execution_mode(&self, session_id: &str, mode: &str) -> Result<(), String> {
        let conn = self.db.lock().expect("host store poisoned");
        conn.execute(
            "INSERT INTO session_projcache (session_id, execution_mode) VALUES (?1, ?2)
             ON CONFLICT(session_id) DO UPDATE SET execution_mode = excluded.execution_mode
             WHERE session_projcache.execution_mode IS NULL",
            [session_id, mode],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Stamp the agent a session started with. Write-once: a continuing run
    /// never re-stamps, so legacy rows keep whatever first ran after the
    /// stamp existed and a session's agent never changes mid-life.
    pub fn stamp_session_agent(&self, session_id: &str, agent: &str) -> Result<(), String> {
        let conn = self.db.lock().expect("host store poisoned");
        conn.execute(
            "INSERT INTO session_projcache (session_id, agent) VALUES (?1, ?2)
             ON CONFLICT(session_id) DO UPDATE SET agent = excluded.agent
             WHERE session_projcache.agent IS NULL",
            [session_id, agent],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// WI-152: scheduled-run origin marker — drives the sidebar Tasks →
    /// Scheduled runs grouping. Idempotent; the value never changes.
    pub fn stamp_session_origin(&self, session_id: &str, origin: &str) -> Result<(), String> {
        let conn = self.db.lock().expect("host store poisoned");
        conn.execute(
            "INSERT INTO session_projcache (session_id, origin) VALUES (?1, ?2)
             ON CONFLICT(session_id) DO UPDATE SET origin = excluded.origin",
            [session_id, origin],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Whether any projection row exists for the session — i.e. an earlier
    /// execute attempt already stamped it (agent/mode/workspace/origin).
    /// Plugin platform P1: the creation-time anchor for write-once origin —
    /// a first turn that failed before writing its log still counts as
    /// created (its agent stamp proves it), so a later plugin continuation
    /// never re-brands the session.
    pub fn session_projection_exists(&self, session_id: &str) -> bool {
        let conn = self.db.lock().expect("host store poisoned");
        conn.query_row(
            "SELECT 1 FROM session_projcache WHERE session_id = ?1",
            [session_id],
            |_| Ok(()),
        )
        .is_ok()
    }

    /// The session's locked execution mode; `None` for sessions created before
    /// the per-session binding existed (UI falls back to standard).
    pub fn execution_mode_of(&self, session_id: &str) -> Option<String> {
        let conn = self.db.lock().expect("host store poisoned");
        conn.query_row(
            "SELECT execution_mode FROM session_projcache WHERE session_id = ?1",
            [session_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten()
    }

    /// Move `session_id` before `before` (or to the end when `None`).
    pub fn insert_before(
        &self,
        workspace_id: &str,
        session_id: &str,
        before: Option<&str>,
    ) -> Result<(), String> {
        let conn = self.db.lock().expect("host store poisoned");
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM workspace_members WHERE session_id = ?1",
            [session_id],
        )
        .map_err(|e| e.to_string())?;
        // BUG-62: the move must carry the projcache row with the member row
        // (attach/detach already maintain it), or the workspace lists and
        // the session projection disagree about where the session lives.
        tx.execute(
            "INSERT INTO session_projcache (session_id, workspace_id)
             VALUES (?1, ?2)
             ON CONFLICT(session_id) DO UPDATE SET workspace_id = excluded.workspace_id",
            rusqlite::params![session_id, workspace_id],
        )
        .map_err(|e| e.to_string())?;
        let target: i64 = match before {
            Some(before) => tx
                .query_row(
                    "SELECT position FROM workspace_members
                     WHERE workspace_id = ?1 AND session_id = ?2",
                    rusqlite::params![workspace_id, before],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?,
            None => tx
                .query_row(
                    "SELECT COALESCE(MAX(position) + 1, 0) FROM workspace_members
                     WHERE workspace_id = ?1",
                    [workspace_id],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?,
        };
        tx.execute(
            "UPDATE workspace_members SET position = position + 1
             WHERE workspace_id = ?1 AND position >= ?2",
            rusqlite::params![workspace_id, target],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO workspace_members (workspace_id, session_id, position)
             VALUES (?1, ?2, ?3)",
            rusqlite::params![workspace_id, session_id, target],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn detach_session(&self, session_id: &str) -> Result<(), String> {
        let conn = self.db.lock().expect("host store poisoned");
        conn.execute(
            "DELETE FROM workspace_members WHERE session_id = ?1",
            [session_id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE session_projcache SET workspace_id = NULL WHERE session_id = ?1",
            [session_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ── projection cache read model ──

    pub fn list_sessions(&self, include_archived: bool) -> Vec<ProjcacheRow> {
        let conn = self.db.lock().expect("host store poisoned");
        let sql = if include_archived {
            "SELECT session_id, title, title_source, workspace_id, archived_at, message_count, agent, origin
             FROM session_projcache ORDER BY session_id"
        } else {
            "SELECT session_id, title, title_source, workspace_id, archived_at, message_count, agent, origin
             FROM session_projcache WHERE archived_at IS NULL ORDER BY session_id"
        };
        let mut stmt = conn.prepare(sql).expect("prepare projcache list");
        stmt.query_map([], |row| {
            Ok(ProjcacheRow {
                session_id: row.get(0)?,
                title: row.get(1)?,
                title_source: row.get(2)?,
                workspace_id: row.get(3)?,
                archived_at: row.get(4)?,
                message_count: row.get::<_, i64>(5)? as u32,
                agent: row.get(6)?,
                origin: row.get(7)?,
            })
        })
        .expect("query projcache")
        .flatten()
        .collect()
    }

    pub fn get(&self, session_id: &str) -> Option<ProjcacheRow> {
        let conn = self.db.lock().expect("host store poisoned");
        conn.query_row(
            "SELECT session_id, title, title_source, workspace_id, archived_at, message_count, agent, origin
             FROM session_projcache WHERE session_id = ?1",
            [session_id],
            |row| {
                Ok(ProjcacheRow {
                    session_id: row.get(0)?,
                    title: row.get(1)?,
                    title_source: row.get(2)?,
                    workspace_id: row.get(3)?,
                    archived_at: row.get(4)?,
                    message_count: row.get::<_, i64>(5)? as u32,
                    agent: row.get(6)?,
                    origin: row.get(7)?,
                })
            },
        )
        .ok()
    }

    pub fn delete_session(&self, session_id: &str) -> Result<(), String> {
        let conn = self.db.lock().expect("host store poisoned");
        conn.execute(
            "DELETE FROM session_projcache WHERE session_id = ?1",
            [session_id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM workspace_members WHERE session_id = ?1",
            [session_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Make an Ungrouped session visible in listings without touching any
    /// member ordering (fork children of ungrouped parents; cold rebuilds).
    pub fn ensure_session_row(&self, session_id: &str) -> Result<(), String> {
        let conn = self.db.lock().expect("host store poisoned");
        conn.execute(
            "INSERT OR IGNORE INTO session_projcache (session_id) VALUES (?1)",
            [session_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Cold-rebuild write of one projection row folded from the durable log by
    /// the caller. The group is restored from the members table (which the row
    /// loss never touched); ordering is never disturbed.
    pub fn restore_session_row(
        &self,
        session_id: &str,
        title: Option<&str>,
        title_source: Option<&str>,
        archived_at: Option<i64>,
        message_count: u32,
        seq_watermark: i64,
    ) -> Result<(), String> {
        let conn = self.db.lock().expect("host store poisoned");
        let workspace_id: Option<String> = conn
            .query_row(
                "SELECT workspace_id FROM workspace_members WHERE session_id = ?1",
                [session_id],
                |row| row.get(0),
            )
            .ok();
        // BUG-44: INSERT OR REPLACE drops the whole row on conflict — the
        // write-once execution_mode/agent stamps (not listed here) fell back
        // to NULL on every cold rebuild. Update only the folded projection
        // columns instead.
        conn.execute(
            "INSERT INTO session_projcache
               (session_id, title, title_source, workspace_id, archived_at, message_count, seq_watermark)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(session_id) DO UPDATE SET
               title = excluded.title,
               title_source = excluded.title_source,
               workspace_id = excluded.workspace_id,
               archived_at = excluded.archived_at,
               message_count = excluded.message_count,
               seq_watermark = excluded.seq_watermark",
            rusqlite::params![
                session_id,
                title,
                title_source,
                workspace_id,
                archived_at,
                message_count,
                seq_watermark
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Record a skill usage event (invocation/activation). Never fails the
    /// caller — ported from the legacy store during the A2a closeout.
    pub fn record_skill_usage(
        &self,
        session_id: Option<&str>,
        project_id: Option<&str>,
        skill: &str,
        version: Option<&str>,
        mode: &str,
    ) {
        let Ok(conn) = self.db.lock() else { return };
        let _ = conn.execute(
            "INSERT INTO skill_usage (session_id, project_id, skill, version, mode, ts)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                session_id,
                project_id,
                skill,
                version,
                mode,
                chrono::Utc::now().timestamp()
            ],
        );
    }

    pub fn list_skill_usage(&self, limit: usize) -> Vec<crate::types::SkillUsageRecord> {
        let Ok(conn) = self.db.lock() else {
            return vec![];
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT session_id, project_id, skill, version, mode, ts
             FROM skill_usage ORDER BY ts DESC, id DESC LIMIT ?1",
        ) else {
            return vec![];
        };
        stmt.query_map(rusqlite::params![limit as i64], |row| {
            Ok(crate::types::SkillUsageRecord {
                session_id: row.get(0)?,
                project_id: row.get(1)?,
                skill: row.get(2)?,
                version: row.get(3)?,
                mode: row.get(4)?,
                ts: row.get(5)?,
            })
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    /// WI-258: upsert one widget-state value with quota enforcement. The value
    /// byte cap and the per-plugin total cap are checked inside one transaction
    /// on the single connection, so concurrent sets cannot oversell and a
    /// rejected write leaves the prior value intact. Returns the stored bytes.
    pub fn widget_state_set(
        &self,
        plugin: &str,
        surface: &str,
        session_id: &str,
        key: &str,
        value_json: &str,
        now_ms: i64,
    ) -> Result<usize, WidgetStateStoreError> {
        let bytes = value_json.len();
        if bytes > WIDGET_STATE_VALUE_MAX {
            return Err(WidgetStateStoreError::ValueTooLarge(bytes));
        }
        let conn = self.db.lock().expect("host store poisoned");
        let tx = conn.unchecked_transaction()?;
        // Byte-accurate sizes: length(CAST(... AS BLOB)) counts UTF-8 bytes,
        // not characters (length() on TEXT counts chars).
        let old: i64 = tx
            .query_row(
                "SELECT length(CAST(value_json AS BLOB)) FROM widget_state
                 WHERE plugin = ?1 AND surface = ?2 AND session_id = ?3 AND key = ?4",
                rusqlite::params![plugin, surface, session_id, key],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let total: i64 = tx.query_row(
            "SELECT COALESCE(SUM(length(CAST(value_json AS BLOB))), 0)
             FROM widget_state WHERE plugin = ?1",
            [plugin],
            |row| row.get(0),
        )?;
        let projected = (total - old) as usize + bytes;
        if projected > WIDGET_STATE_PLUGIN_MAX {
            return Err(WidgetStateStoreError::Quota {
                used: projected,
                limit: WIDGET_STATE_PLUGIN_MAX,
            });
        }
        tx.execute(
            "INSERT INTO widget_state (plugin, surface, session_id, key, value_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(plugin, surface, session_id, key)
             DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
            rusqlite::params![plugin, surface, session_id, key, value_json, now_ms],
        )?;
        tx.commit()?;
        Ok(bytes)
    }

    /// WI-258: read one value (raw JSON text + updated_at), or None if absent.
    pub fn widget_state_get(
        &self,
        plugin: &str,
        surface: &str,
        session_id: &str,
        key: &str,
    ) -> Result<Option<(String, i64)>, WidgetStateStoreError> {
        let conn = self.db.lock().expect("host store poisoned");
        let row = conn
            .query_row(
                "SELECT value_json, updated_at FROM widget_state
                 WHERE plugin = ?1 AND surface = ?2 AND session_id = ?3 AND key = ?4",
                rusqlite::params![plugin, surface, session_id, key],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?;
        Ok(row)
    }

    /// WI-258: delete one value (idempotent). Returns whether a row existed.
    pub fn widget_state_delete(
        &self,
        plugin: &str,
        surface: &str,
        session_id: &str,
        key: &str,
    ) -> Result<bool, WidgetStateStoreError> {
        let conn = self.db.lock().expect("host store poisoned");
        let n = conn.execute(
            "DELETE FROM widget_state
             WHERE plugin = ?1 AND surface = ?2 AND session_id = ?3 AND key = ?4",
            rusqlite::params![plugin, surface, session_id, key],
        )?;
        Ok(n > 0)
    }

    /// WI-258: list key metadata for a plugin, optionally narrowed by surface
    /// and/or session_id. Never returns value payloads (keeps responses small).
    pub fn widget_state_list(
        &self,
        plugin: &str,
        surface: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<Vec<WidgetStateKeyInfo>, WidgetStateStoreError> {
        let conn = self.db.lock().expect("host store poisoned");
        let mut sql = String::from(
            "SELECT key, surface, session_id, length(CAST(value_json AS BLOB)), updated_at
             FROM widget_state WHERE plugin = ?1",
        );
        let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = vec![Box::new(plugin.to_string())];
        if let Some(surface) = surface {
            sql.push_str(" AND surface = ?2");
            params.push(Box::new(surface.to_string()));
        }
        if let Some(session_id) = session_id {
            sql.push_str(if surface.is_some() { " AND session_id = ?3" } else { " AND session_id = ?2" });
            params.push(Box::new(session_id.to_string()));
        }
        sql.push_str(" ORDER BY updated_at DESC, key ASC");
        let refs: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|b| b.as_ref()).collect();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok(WidgetStateKeyInfo {
                    key: row.get(0)?,
                    surface: row.get(1)?,
                    session_id: row.get(2)?,
                    bytes: row.get::<_, i64>(3)? as usize,
                    updated_at: row.get(4)?,
                })
            })?
            .filter_map(Result::ok)
            .collect();
        Ok(rows)
    }

    /// WI-258: total bytes currently stored for a plugin (quota introspection).
    pub fn widget_state_usage_bytes(&self, plugin: &str) -> Result<usize, WidgetStateStoreError> {
        let conn = self.db.lock().expect("host store poisoned");
        let total: i64 = conn.query_row(
            "SELECT COALESCE(SUM(length(CAST(value_json AS BLOB))), 0)
             FROM widget_state WHERE plugin = ?1",
            [plugin],
            |row| row.get(0),
        )?;
        Ok(total as usize)
    }

    /// WI-258: drop every state row owned by a plugin (uninstall cleanup).
    pub fn widget_state_delete_for_plugin(&self, plugin: &str) -> Result<usize, WidgetStateStoreError> {
        let conn = self.db.lock().expect("host store poisoned");
        let n = conn.execute("DELETE FROM widget_state WHERE plugin = ?1", [plugin])?;
        Ok(n)
    }
}

fn ensure_projcache_row(conn: &Connection, session_id: &str) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT OR IGNORE INTO session_projcache (session_id) VALUES (?1)",
        [session_id],
    )?;
    Ok(())
}

fn upsert_title(
    conn: &Connection,
    session_id: &str,
    title: Option<String>,
    source: Option<String>,
) -> Result<(), rusqlite::Error> {
    ensure_projcache_row(conn, session_id)?;
    let Some(title) = title else {
        // A user-sourced null title clears the override so fallback titles
        // (task-derived) apply again; non-user events never carry null.
        if source.as_deref() == Some("user") {
            conn.execute(
                "UPDATE session_projcache SET title = NULL, title_source = NULL
                 WHERE session_id = ?1",
                rusqlite::params![session_id],
            )?;
        }
        return Ok(());
    };
    let source = source.unwrap_or_else(|| "fallback".into());
    if source == "user" {
        conn.execute(
            "UPDATE session_projcache SET title = ?2, title_source = ?3 WHERE session_id = ?1",
            rusqlite::params![session_id, title, source],
        )?;
    } else {
        // fallback/provider only apply when the current title is not pinned
        // AND a provider (LLM-generated) title has not landed: re-stamping
        // the fallback with every new task text made the sidebar title churn
        // across the whole session (task → LLM title → next task → …).
        conn.execute(
            "UPDATE session_projcache SET title = ?2, title_source = ?3
             WHERE session_id = ?1
               AND COALESCE(title_source, '') NOT IN ('user', 'provider')",
            rusqlite::params![session_id, title, source],
        )?;
    }
    Ok(())
}

fn upsert_archived(
    conn: &Connection,
    session_id: &str,
    archived: bool,
) -> Result<(), rusqlite::Error> {
    ensure_projcache_row(conn, session_id)?;
    conn.execute(
        "UPDATE session_projcache SET archived_at = ?2 WHERE session_id = ?1",
        rusqlite::params![session_id, if archived { Some(now_ms()) } else { None }],
    )?;
    Ok(())
}

fn bump_message_count(
    conn: &Connection,
    session_id: &str,
    seq: u64,
) -> Result<(), rusqlite::Error> {
    ensure_projcache_row(conn, session_id)?;
    conn.execute(
        "UPDATE session_projcache SET message_count = message_count + 1
         WHERE session_id = ?1 AND seq_watermark < ?2",
        rusqlite::params![session_id, seq as i64],
    )?;
    Ok(())
}

fn advance_watermark(conn: &Connection, session_id: &str, seq: u64) -> Result<(), rusqlite::Error> {
    conn.execute(
        "UPDATE session_projcache SET seq_watermark = MAX(seq_watermark, ?2)
         WHERE session_id = ?1",
        rusqlite::params![session_id, seq as i64],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cordis_rslite::EventBus;
    use starriver_kernel::json::JsonValue;
    use starriver_kernel::session::{AppendOptions, Session, SessionId};

    fn title_event(title: &str, source: &str) -> JsonValue {
        JsonValue::Object(vec![
            ("title".into(), JsonValue::String(title.into())),
            ("source".into(), JsonValue::String(source.into())),
        ])
    }

    fn archived_event(archived: bool) -> JsonValue {
        JsonValue::Object(vec![("archived".into(), JsonValue::Bool(archived))])
    }

    fn assistant_event() -> JsonValue {
        JsonValue::Object(vec![(
            "message".into(),
            JsonValue::Object(vec![("content".into(), JsonValue::Array(vec![]))]),
        )])
    }

    fn chunk_event() -> JsonValue {
        JsonValue::Object(vec![(
            "chunk".into(),
            JsonValue::Object(vec![
                ("type".into(), JsonValue::String("reasoning-delta".into())),
                ("index".into(), JsonValue::UInt(0)),
                ("text".into(), JsonValue::String("think".into())),
            ]),
        )])
    }

    #[test]
    fn workspace_resolve_is_idempotent_and_titles_default_to_basename() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("my-project");
        std::fs::create_dir_all(&path).unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();

        let (id, created) = store.resolve_workspace(path.to_str().unwrap()).unwrap();
        assert!(created);
        let (id2, created2) = store.resolve_workspace(path.to_str().unwrap()).unwrap();
        assert!(!created2);
        assert_eq!(id, id2);

        let views = store.list_workspaces();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].title, "my-project");
        assert!(views[0].session_ids.is_empty());
    }

    #[test]
    fn workspace_resolve_rejects_missing_path() {
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        assert!(store
            .resolve_workspace(dir.path().join("nope").to_str().unwrap())
            .is_err());
    }

    /// Pin-to-top: pinned workspaces sort above the rest, newest pin first;
    /// unpinning drops back to the legacy created_at order.
    #[test]
    fn workspace_pin_sorts_pinned_first_newest_on_top() {
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        let mut ids = Vec::new();
        for name in ["alpha", "beta", "gamma"] {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            let (id, _) = store.resolve_workspace(path.to_str().unwrap()).unwrap();
            ids.push(id);
            // created_at is ms-granular; space the births so the unpinned
            // order is deterministic.
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let titles = || -> Vec<String> {
            store.list_workspaces().into_iter().map(|w| w.title).collect()
        };
        assert_eq!(titles(), vec!["alpha", "beta", "gamma"]);

        store.set_workspace_pinned(&ids[1], true).unwrap();
        assert_eq!(titles(), vec!["beta", "alpha", "gamma"]);

        std::thread::sleep(std::time::Duration::from_millis(2));
        store.set_workspace_pinned(&ids[0], true).unwrap();
        assert_eq!(titles(), vec!["alpha", "beta", "gamma"]); // newest pin on top
        assert!(store.list_workspaces()[0].pinned_at.is_some());

        // Rename keeps the pin.
        store.rename_workspace(&ids[0], "alpha-renamed").unwrap();
        assert_eq!(titles()[0], "alpha-renamed");
        assert!(store.list_workspaces()[0].pinned_at.is_some());

        store.set_workspace_pinned(&ids[0], false).unwrap();
        assert_eq!(titles(), vec!["beta", "alpha-renamed", "gamma"]);
        store.set_workspace_pinned(&ids[1], false).unwrap();
        assert_eq!(titles(), vec!["alpha-renamed", "beta", "gamma"]);
        assert!(store.list_workspaces().iter().all(|w| w.pinned_at.is_none()));
    }

    #[test]
    fn workspace_pin_unknown_id_errors() {
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        let err = store.set_workspace_pinned("/no/such/ws", true).unwrap_err();
        assert_eq!(err, "workspace not found");
    }

    /// The pinned_at ALTER is idempotent: reopening an already-migrated (and
    /// already-pinned) store keeps the pin and does not fail on the column.
    #[test]
    fn workspace_pin_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("host.db");
        let path = dir.path().join("proj");
        std::fs::create_dir_all(&path).unwrap();
        let id = {
            let store = HostStore::open(db.clone(), EventBus::new()).unwrap();
            let (id, _) = store.resolve_workspace(path.to_str().unwrap()).unwrap();
            store.set_workspace_pinned(&id, true).unwrap();
            id
        };
        let store = HostStore::open(db, EventBus::new()).unwrap();
        let views = store.list_workspaces();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].id, id);
        assert!(views[0].pinned_at.is_some());
    }

    /// BUG-P1 regression: re-pinning must ALWAYS hoist the workspace to the
    /// top of the pinned group. Raw `now_ms()` stamps broke "newest pin on
    /// top" whenever the wall clock tied an existing stamp (two pins in the
    /// same millisecond) or stepped backwards (NTP correction): the re-pin
    /// then stamped a value <= the incumbent and the row sank instead of
    /// rising. The skew below stands in for both cases deterministically.
    #[test]
    fn workspace_pin_repin_always_hoists_even_with_skewed_stamps() {
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        let mut ids = Vec::new();
        for name in ["alpha", "beta"] {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            let (id, _) = store.resolve_workspace(path.to_str().unwrap()).unwrap();
            ids.push(id);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        store.set_workspace_pinned(&ids[0], true).unwrap();
        store.set_workspace_pinned(&ids[1], true).unwrap();
        // Existing stamps ahead of the wall clock (same-ms tie / clock step).
        let future = now_ms() + 10_000;
        store
            .db
            .lock()
            .unwrap()
            .execute("UPDATE workspaces SET pinned_at = ?1", [future])
            .unwrap();
        store.set_workspace_pinned(&ids[1], true).unwrap();
        let views = store.list_workspaces();
        assert_eq!(views[0].id, ids[1], "re-pinned workspace must hoist to top");
        assert!(
            views[0].pinned_at.unwrap() > future,
            "fresh stamp must outrank every incumbent stamp"
        );
    }

    /// BUG-P1 companion: rapid successive pins must never share a stamp,
    /// otherwise the created_at tiebreak silently reorders the pinned group.
    #[test]
    fn workspace_pin_stamps_are_strictly_monotonic() {
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        let mut stamps = Vec::new();
        for i in 0..6 {
            let path = dir.path().join(format!("ws{i}"));
            std::fs::create_dir_all(&path).unwrap();
            let (id, _) = store.resolve_workspace(path.to_str().unwrap()).unwrap();
            store.set_workspace_pinned(&id, true).unwrap();
            stamps.push(store.list_workspaces()[0].pinned_at.unwrap());
        }
        for pair in stamps.windows(2) {
            assert!(pair[1] > pair[0], "pin stamps must strictly increase: {stamps:?}");
        }
    }

    /// BUG-P2 regression: a non-integer pinned_at (corrupt row, hand-edited
    /// db, future schema drift) must not make the whole workspace vanish
    /// from the sidebar — rows.flatten() silently dropped the errored row.
    /// It must also degrade to the UNPINNED group in the sort order, not
    /// hijack the top slot (TEXT sorts above INTEGER in SQLite DESC).
    #[test]
    fn workspace_pin_corrupt_stamp_does_not_hide_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        let mut ids = Vec::new();
        for name in ["proj", "other"] {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            let (id, _) = store.resolve_workspace(path.to_str().unwrap()).unwrap();
            ids.push(id);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        store.set_workspace_pinned(&ids[0], true).unwrap();
        store.set_workspace_pinned(&ids[1], true).unwrap();
        store
            .db
            .lock()
            .unwrap()
            .execute("UPDATE workspaces SET pinned_at = 'garbage' WHERE id = ?1", [&ids[0]])
            .unwrap();
        let views = store.list_workspaces();
        assert_eq!(views.len(), 2, "corrupt stamp must not drop the workspace");
        // The intact pin stays on top; the corrupt row falls back to the
        // unpinned group (created_at order) instead of sorting above it.
        assert_eq!(views[0].id, ids[1]);
        assert_eq!(views[1].id, ids[0]);
        assert!(views[1].pinned_at.is_none());
    }

    /// BUG-P3 regression: the check-then-ALTER migration races when two
    /// processes open the same legacy db at once (daemon + TUI): both see
    /// the column missing, both ALTER, the loser dies with "duplicate
    /// column name" and the store fails to open.
    #[test]
    fn workspace_pin_migration_survives_concurrent_open() {
        use std::sync::{Arc, Barrier};
        for round in 0..8 {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("host.db");
            // Legacy schema: workspaces without pinned_at, projcache without
            // execution_mode — every racer must run the additive ALTERs.
            Connection::open(&db)
                .unwrap()
                .execute_batch(
                    "CREATE TABLE workspaces (
                       id TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE,
                       title TEXT NOT NULL, created_at INTEGER NOT NULL,
                       updated_at INTEGER NOT NULL);
                     CREATE TABLE session_projcache (
                       session_id TEXT PRIMARY KEY, title TEXT, title_source TEXT,
                       workspace_id TEXT, archived_at INTEGER,
                       message_count INTEGER NOT NULL DEFAULT 0,
                       seq_watermark INTEGER NOT NULL DEFAULT 0);",
                )
                .unwrap();
            let barrier = Arc::new(Barrier::new(4));
            let mut handles = Vec::new();
            for _ in 0..4 {
                let db = db.clone();
                let b = Arc::clone(&barrier);
                handles.push(std::thread::spawn(move || {
                    b.wait();
                    HostStore::open(db, EventBus::new())
                }));
            }
            let errs: Vec<String> = handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .filter_map(|r| r.err().map(|e| e.to_string()))
                .collect();
            assert!(errs.is_empty(), "round {round}: concurrent open failed: {errs:?}");
        }
    }

    /// BUG-P3: the open retry loop must only swallow transient lock errors.
    /// A non-lock failure (here: the path is a directory, not a SQLite file)
    /// propagates immediately instead of being retried or masked.
    #[test]
    fn open_propagates_non_lock_error() {
        let dir = tempfile::tempdir().unwrap();
        let result = HostStore::open(dir.path().to_path_buf(), EventBus::new());
        assert!(result.is_err(), "opening a directory as a DB must fail");
    }

    /// BUG-44 regression: `stamp_execution_mode` is documented write-once
    /// ("the first execute fixes the mode") and `restore_session_row` is the
    /// cold-rebuild path run by projection reconciliation on every session
    /// list. INSERT OR REPLACE dropped the unlisted execution_mode/agent
    /// columns back to NULL, silently un-fixing the mode (and letting a later
    /// stamp overwrite it, breaking the lifetime invariant).
    #[test]
    fn restore_session_row_preserves_write_once_stamps() {
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        store.stamp_execution_mode("s-restore", "plan").unwrap();
        store.stamp_session_agent("s-restore", "coding").unwrap();
        assert_eq!(
            store.execution_mode_of("s-restore").as_deref(),
            Some("plan")
        );

        // A projcache row loss triggers the cold rebuild with only the
        // folded projection columns.
        store
            .restore_session_row("s-restore", Some("t"), Some("provider"), None, 3, 9)
            .unwrap();
        assert_eq!(
            store.execution_mode_of("s-restore").as_deref(),
            Some("plan"),
            "cold rebuild must not clear the write-once execution mode"
        );
        // The write-once contract still holds after the rebuild: a later
        // stamp for the same session is ignored.
        store.stamp_execution_mode("s-restore", "goal").unwrap();
        assert_eq!(
            store.execution_mode_of("s-restore").as_deref(),
            Some("plan"),
            "first execute still fixes the mode after a cold rebuild"
        );
        // Same write-once contract for the agent stamp: a second stamp is
        // ignored, and the rebuild must not have cleared it either (the
        // second stamp would then "succeed" and change the agent mid-life).
        store.stamp_session_agent("s-restore", "other").unwrap();
        let agent_fixed = store
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT agent FROM session_projcache WHERE session_id = 's-restore'",
                [],
                |row| row.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten();
        assert_eq!(
            agent_fixed.as_deref(),
            Some("coding"),
            "rebuild must keep the agent stamp and a later stamp must not change it"
        );
    }

    /// The synthetic sidebar buckets ("Ungrouped"/"Tasks") own their names: a
    /// directory with such a basename cannot be resolved into a workspace, and
    /// attach_by_path skips it silently instead of minting a colliding group.
    #[test]
    fn reserved_group_names_reject_creation_and_skip_auto_attach() {
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();

        let reserved = dir.path().join("Ungrouped");
        std::fs::create_dir_all(&reserved).unwrap();
        assert!(store.resolve_workspace(reserved.to_str().unwrap()).is_err());
        // Re-resolving a pre-reservation workspace still works (regrouping).
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let (id, created) = store.resolve_workspace(proj.to_str().unwrap()).unwrap();
        assert!(created);
        assert!(store.rename_workspace(&id, "Tasks").is_err());
        store.rename_workspace(&id, "real name").unwrap();

        // attach_by_path over a reserved-name directory: skipped, no error,
        // and no colliding group ever appears.
        store
            .attach_by_path(reserved.to_str().unwrap(), "s-res")
            .unwrap();
        assert!(store
            .list_workspaces()
            .iter()
            .all(|w| w.title != "Ungrouped"));
    }

    #[test]
    fn attach_prepends_and_insert_before_reorders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p");
        std::fs::create_dir_all(&path).unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        let (ws, _) = store.resolve_workspace(path.to_str().unwrap()).unwrap();

        store.attach_session(&ws, "s1").unwrap();
        store.attach_session(&ws, "s2").unwrap();
        store.attach_session(&ws, "s3").unwrap();
        let order = store.list_workspaces()[0].session_ids.clone();
        assert_eq!(
            order,
            vec!["s3".to_string(), "s2".to_string(), "s1".to_string()]
        );

        // Move s1 before s2.
        store.insert_before(&ws, "s1", Some("s2")).unwrap();
        let order = store.list_workspaces()[0].session_ids.clone();
        assert_eq!(
            order,
            vec!["s3".to_string(), "s1".to_string(), "s2".to_string()]
        );

        // Move s3 to the end.
        store.insert_before(&ws, "s3", None).unwrap();
        let order = store.list_workspaces()[0].session_ids.clone();
        assert_eq!(
            order,
            vec!["s1".to_string(), "s2".to_string(), "s3".to_string()]
        );
    }

    #[test]
    #[test]
    fn user_null_title_clears_the_override() {
        // Round-10 regression: rename(None) writes a user-sourced null title
        // — the projection must clear the pin so fallback titles apply again.
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        upsert_title(
            &store.db.lock().unwrap(),
            "s1",
            Some("Pinned".into()),
            Some("user".into()),
        )
        .unwrap();
        upsert_title(&store.db.lock().unwrap(), "s1", None, Some("user".into())).unwrap();
        let rows = store.list_sessions(false);
        let row = rows.iter().find(|r| r.session_id == "s1").unwrap();
        assert_eq!(row.title, None);
        assert_eq!(row.title_source, None);
        // A non-user null event must NOT clear a pin.
        upsert_title(
            &store.db.lock().unwrap(),
            "s1",
            Some("Pinned".into()),
            Some("user".into()),
        )
        .unwrap();
        upsert_title(
            &store.db.lock().unwrap(),
            "s1",
            None,
            Some("fallback".into()),
        )
        .unwrap();
        let rows = store.list_sessions(false);
        let row = rows.iter().find(|r| r.session_id == "s1").unwrap();
        assert_eq!(row.title.as_deref(), Some("Pinned"));
    }

    #[test]
    fn fallback_title_never_overrides_provider_or_user_titles() {
        // Title-churn regression: every execute used to append a fallback title
        // reset to the task text; once the provider (LLM) title settles, later fallbacks
        // must not overwrite it (same for user pins) — or the sidebar title flips on every message.
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        let upsert = |title: Option<&str>, source: &str| {
            upsert_title(
                &store.db.lock().unwrap(),
                "s1",
                title.map(String::from),
                Some(source.into()),
            )
            .unwrap();
        };
        let title_of = || {
            store
                .list_sessions(false)
                .iter()
                .find(|r| r.session_id == "s1")
                .unwrap()
                .title
                .clone()
        };

        upsert(Some("task A"), "fallback");
        assert_eq!(title_of().as_deref(), Some("task A"));
        upsert(Some("语义标题"), "provider");
        assert_eq!(title_of().as_deref(), Some("语义标题"));
        // Later sends' fallback no longer overwrites the provider title.
        upsert(Some("task B"), "fallback");
        assert_eq!(title_of().as_deref(), Some("语义标题"));
        // User pins rank highest and are immune to fallback.
        upsert(Some("手动命名"), "user");
        upsert(Some("task C"), "fallback");
        assert_eq!(title_of().as_deref(), Some("手动命名"));
    }

    #[test]
    fn delete_workspace_keeps_stale_session_marker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p");
        std::fs::create_dir_all(&path).unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        let (ws, _) = store.resolve_workspace(path.to_str().unwrap()).unwrap();
        store.attach_session(&ws, "s1").unwrap();
        store.delete_workspace(&ws).unwrap();
        assert!(store.list_workspaces().is_empty());
        assert!(store.get("s1").is_some());
        // The stale workspace_id is load-bearing: NULL would make the orphaned
        // Coding session indistinguishable from a Chat conversation.
        assert!(store.get("s1").unwrap().workspace_id.is_some());
    }

    #[test]
    fn execution_mode_stamp_is_write_once() {
        // binding: the first execute stamps and locks — later stamps do not
        // change the value; sessions predating the binding read None.
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        assert_eq!(store.execution_mode_of("s1"), None);
        store.stamp_execution_mode("s1", "plan").unwrap();
        assert_eq!(store.execution_mode_of("s1").as_deref(), Some("plan"));
        // A second stamp (e.g. a repeated execute) must not overwrite the lock.
        store.stamp_execution_mode("s1", "goal").unwrap();
        assert_eq!(store.execution_mode_of("s1").as_deref(), Some("plan"));
    }

    #[test]
    fn delete_workspace_removes_membership_rows() {
        // The members table declares ON DELETE CASCADE, which only fires with
        // `PRAGMA foreign_keys = ON`; without it rows leak per deleted group.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p");
        std::fs::create_dir_all(&path).unwrap();
        let db_path = dir.path().join("host.db");
        let store = HostStore::open(db_path.clone(), EventBus::new()).unwrap();
        let (ws, _) = store.resolve_workspace(path.to_str().unwrap()).unwrap();
        store.attach_session(&ws, "s1").unwrap();

        store.delete_workspace(&ws).unwrap();

        // Read the members table through a second connection (WAL allows it).
        let conn = Connection::open(&db_path).unwrap();
        let members: i64 = conn
            .query_row("SELECT COUNT(*) FROM workspace_members", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(members, 0, "membership rows must not outlive the group");
    }

    #[tokio::test]
    async fn attach_session_to_unknown_workspace_is_rejected() {
        // With referential integrity on, attaching to a missing group is an
        // error instead of silently writing an orphan member row.
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        assert!(store.attach_session("no-such-workspace", "s1").is_err());
    }

    #[tokio::test]
    async fn projection_folds_title_archive_and_counts() {
        let bus = EventBus::new();
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), bus.clone()).unwrap();
        let session = Session::new(SessionId("s1".into()), bus.clone());

        session
            .append_with(
                "session/title",
                title_event("hello task", "fallback"),
                AppendOptions::default(),
            )
            .unwrap();
        session
            .append_with(
                "assistant/message",
                assistant_event(),
                AppendOptions::default(),
            )
            .unwrap();
        session
            .append_with(
                "assistant/message",
                assistant_event(),
                AppendOptions::default(),
            )
            .unwrap();
        session
            .append_with(
                "session/archived",
                archived_event(true),
                AppendOptions::default(),
            )
            .unwrap();

        let row = store.get("s1").unwrap();
        assert_eq!(row.title.as_deref(), Some("hello task"));
        assert_eq!(row.title_source.as_deref(), Some("fallback"));
        assert_eq!(row.message_count, 2);
        assert!(row.archived_at.is_some());
    }

    #[tokio::test]
    async fn chunk_events_skip_projection_entirely() {
        // Streaming deltas are the log's overwhelming majority (41,686 in one
        // 12-minute turn); they must not touch the projection — the per-chunk
        // watermark advance ran one autocommit UPDATE per token inline on the
        // agent's streaming thread.
        let bus = EventBus::new();
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), bus.clone()).unwrap();
        let session = Session::new(SessionId("s1".into()), bus.clone());

        session
            .append_with("assistant/chunk", chunk_event(), AppendOptions::default())
            .unwrap();
        assert!(
            store.get("s1").is_none(),
            "chunk events must not create or advance a projection row"
        );

        // The skip must not break counting: a later assistant message still
        // bumps (and advances the watermark past the skipped seq).
        session
            .append_with(
                "assistant/message",
                assistant_event(),
                AppendOptions::default(),
            )
            .unwrap();
        assert_eq!(store.get("s1").unwrap().message_count, 1);
    }

    #[tokio::test]
    async fn user_title_pin_wins_over_later_fallback() {
        let bus = EventBus::new();
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), bus.clone()).unwrap();
        let session = Session::new(SessionId("s1".into()), bus.clone());

        session
            .append_with(
                "session/title",
                title_event("auto", "fallback"),
                AppendOptions::default(),
            )
            .unwrap();
        session
            .append_with(
                "session/title",
                title_event("pinned", "user"),
                AppendOptions::default(),
            )
            .unwrap();
        session
            .append_with(
                "session/title",
                title_event("newer-auto", "provider"),
                AppendOptions::default(),
            )
            .unwrap();

        let row = store.get("s1").unwrap();
        assert_eq!(row.title.as_deref(), Some("pinned"));
        assert_eq!(row.title_source.as_deref(), Some("user"));
    }
}

// ── BUG-62 regression (round 5): cross-workspace move updates projcache ──
#[cfg(test)]
mod round5_tests {
    use super::*;
    use cordis_rslite::EventBus;

    /// `attach_session` and `detach_session` both maintain
    /// session_projcache.workspace_id; `insert_before` (the drag-and-drop
    /// move) must too, or list_sessions(Some(ws)) and the workspace member
    /// list disagree about where the session lives.
    #[test]
    fn insert_before_updates_the_projcache_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        let ws_a = dir.path().join("project-a");
        let ws_b = dir.path().join("project-b");
        std::fs::create_dir_all(&ws_a).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();
        let (a, _) = store.resolve_workspace(ws_a.to_str().unwrap()).unwrap();
        let (b, _) = store.resolve_workspace(ws_b.to_str().unwrap()).unwrap();

        store.attach_session(&a, "s-move").unwrap();
        store.insert_before(&b, "s-move", None).unwrap();
        assert_eq!(
            store.get("s-move").and_then(|row| row.workspace_id),
            Some(b.clone()),
            "moving a session across workspaces must move the projcache row too"
        );
    }

    // ── WI-258: widget_state ──────────────────────────────────────────────

    /// A JSON string value of exactly `n` UTF-8 bytes (n >= 2).
    fn json_str_bytes(n: usize) -> String {
        format!("\"{}\"", "a".repeat(n - 2))
    }

    #[test]
    fn widget_state_set_get_delete_list_roundtrip_and_scope() {
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        // plugin-global (surface '', session '')
        store.widget_state_set("demo", "", "", "mode", "\"rigorous\"", 100).unwrap();
        // tab-scoped
        store.widget_state_set("demo", "workbench", "", "cols", "[1,2]", 200).unwrap();
        // session-scoped
        store.widget_state_set("demo", "workbench", "s1", "run", "\"r-1\"", 300).unwrap();

        assert_eq!(
            store.widget_state_get("demo", "", "", "mode").unwrap(),
            Some(("\"rigorous\"".to_string(), 100))
        );
        assert_eq!(store.widget_state_get("demo", "", "", "absent").unwrap(), None);
        // scope isolation: same key, different surface/session is a different row
        assert_eq!(store.widget_state_get("demo", "workbench", "", "mode").unwrap(), None);

        // upsert overwrites value + timestamp
        store.widget_state_set("demo", "", "", "mode", "\"fast\"", 400).unwrap();
        assert_eq!(
            store.widget_state_get("demo", "", "", "mode").unwrap(),
            Some(("\"fast\"".to_string(), 400))
        );

        // list: all 3 keys for the plugin; narrowed by surface/session
        let all = store.widget_state_list("demo", None, None).unwrap();
        assert_eq!(all.len(), 3);
        let tab = store.widget_state_list("demo", Some("workbench"), None).unwrap();
        assert_eq!(tab.len(), 2);
        let sess = store.widget_state_list("demo", Some("workbench"), Some("s1")).unwrap();
        assert_eq!(sess.len(), 1);
        assert_eq!(sess[0].key, "run");
        assert_eq!(sess[0].bytes, "\"r-1\"".len());

        // delete is idempotent
        assert!(store.widget_state_delete("demo", "", "", "mode").unwrap());
        assert!(!store.widget_state_delete("demo", "", "", "mode").unwrap());
        assert_eq!(store.widget_state_get("demo", "", "", "mode").unwrap(), None);
    }

    #[test]
    fn widget_state_value_cap_rejects_oversized() {
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        // exactly the cap is allowed
        let max = json_str_bytes(WIDGET_STATE_VALUE_MAX);
        store.widget_state_set("demo", "", "", "big", &max, 1).unwrap();
        // one byte over → ValueTooLarge, prior value intact
        let over = json_str_bytes(WIDGET_STATE_VALUE_MAX + 1);
        let err = store.widget_state_set("demo", "", "", "big", &over, 2).unwrap_err();
        assert!(matches!(err, WidgetStateStoreError::ValueTooLarge(b) if b == WIDGET_STATE_VALUE_MAX + 1));
        assert_eq!(store.widget_state_get("demo", "", "", "big").unwrap().unwrap().0, max);
    }

    #[test]
    fn widget_state_plugin_quota_no_oversell_and_original_intact() {
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        // fill to exactly 1MB with 16 max-size values
        let chunk = json_str_bytes(WIDGET_STATE_VALUE_MAX);
        for i in 0..16 {
            store.widget_state_set("demo", "", "", &format!("k{i}"), &chunk, i).unwrap();
        }
        assert_eq!(store.widget_state_usage_bytes("demo").unwrap(), WIDGET_STATE_PLUGIN_MAX);
        // one more byte over the total → Quota, nothing written
        let err = store.widget_state_set("demo", "", "", "extra", "\"\"", 99).unwrap_err();
        assert!(matches!(err, WidgetStateStoreError::Quota { limit, .. } if limit == WIDGET_STATE_PLUGIN_MAX));
        assert_eq!(store.widget_state_usage_bytes("demo").unwrap(), WIDGET_STATE_PLUGIN_MAX);
        assert_eq!(store.widget_state_get("demo", "", "", "extra").unwrap(), None);
        // overwriting an existing key does not double-count (old bytes subtracted)
        store.widget_state_set("demo", "", "", "k0", &chunk, 100).unwrap();
        assert_eq!(store.widget_state_usage_bytes("demo").unwrap(), WIDGET_STATE_PLUGIN_MAX);
        // another plugin has its own budget
        store.widget_state_set("other", "", "", "x", &chunk, 1).unwrap();
        assert_eq!(store.widget_state_usage_bytes("other").unwrap(), WIDGET_STATE_VALUE_MAX);
    }

    #[test]
    fn widget_state_quota_counts_utf8_bytes_not_chars() {
        let dir = tempfile::tempdir().unwrap();
        let store = HostStore::open(dir.path().join("host.db"), EventBus::new()).unwrap();
        // "中文" = 2 quote bytes + 6 UTF-8 bytes = 8 bytes (4 chars)
        let v = "\"中文\"";
        assert_eq!(v.len(), 8);
        store.widget_state_set("demo", "", "", "k", v, 1).unwrap();
        assert_eq!(store.widget_state_usage_bytes("demo").unwrap(), 8);
        assert_eq!(store.widget_state_list("demo", None, None).unwrap()[0].bytes, 8);
    }

    #[test]
    fn widget_state_delete_for_plugin_and_persistence_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("host.db");
        {
            let store = HostStore::open(db.clone(), EventBus::new()).unwrap();
            store.widget_state_set("demo", "", "", "a", "1", 1).unwrap();
            store.widget_state_set("demo", "tab", "s", "b", "2", 2).unwrap();
            store.widget_state_set("keep", "", "", "c", "3", 3).unwrap();
        }
        // reopen → durable recovery
        let store = HostStore::open(db.clone(), EventBus::new()).unwrap();
        assert_eq!(store.widget_state_get("demo", "", "", "a").unwrap(), Some(("1".to_string(), 1)));
        assert_eq!(store.widget_state_get("demo", "tab", "s", "b").unwrap(), Some(("2".to_string(), 2)));
        // uninstall cleanup drops only the target plugin
        assert_eq!(store.widget_state_delete_for_plugin("demo").unwrap(), 2);
        assert_eq!(store.widget_state_list("demo", None, None).unwrap().len(), 0);
        assert_eq!(store.widget_state_get("keep", "", "", "c").unwrap(), Some(("3".to_string(), 3)));
    }
}
