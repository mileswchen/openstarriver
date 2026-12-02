//! Plugin platform P2: the plugin-task execution primitive (`pluginTask.*`).
//!
//! "Sessionless" here means **sessionless on every chat surface**, not
//! sessionless in storage: a plugin task still runs on the session engine
//! (agent loop, approvals, audit log and resume all hang off sessions), but
//! its internal task session is stamped `plugin:<name>` and excluded from
//! `session.list` (default), `session.listArchived`, `sessions.running` and
//! the sidebar. The `runId` handle returned by [`HostRuntime::plugin_task_run`]
//! is the only access path, and every method ownership-checks it against the
//! calling plugin's origin — a plugin can never read, steer or cancel another
//! plugin's runs or a user chat.
//!
//! Audit is explicit, never silent: runs are retained (no auto-delete, no
//! auto-archive) and enumerable via [`HostRuntime::plugin_task_list`] or
//! `session.list?origin=plugin:<name>`.
//!
//! The facade is synchronous and meant to be called from the protocol
//! server's blocking pool (like every other catalog handler).

use crate::runtime::WaitTurnOutcome;
use crate::types::{ChatMessage, SessionInfo};
use crate::HostRuntime;
use serde_json::Value;
use starriver_kernel::agent::AgentRegistry;
use tokio::sync::broadcast::Receiver;

/// Typed facade errors so the protocol layer can map stable wire codes
/// (FORBIDDEN / NOT_FOUND / INVALID_PARAMS / SESSION_BUSY / INTERNAL)
/// instead of parsing message strings.
#[derive(Debug)]
pub enum PluginTaskError {
    /// The run exists but belongs to another plugin or a user chat.
    Forbidden(String),
    /// No such run handle.
    NotFound(String),
    /// Malformed plugin identity or parameters.
    InvalidParams(String),
    /// WI-257: the run's pending-task queue is full (carries current depth).
    QueueFull(usize),
    /// Underlying host failure (busy turn, model error, ...). The protocol
    /// layer applies the same `SESSION_BUSY:` prefix split as `session.execute`.
    Host(anyhow::Error),
}

impl std::fmt::Display for PluginTaskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Forbidden(m) | Self::NotFound(m) | Self::InvalidParams(m) => f.write_str(m),
            Self::QueueFull(depth) => write!(f, "task queue is full ({depth} pending)"),
            Self::Host(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for PluginTaskError {}

impl From<anyhow::Error> for PluginTaskError {
    fn from(e: anyhow::Error) -> Self {
        Self::Host(e)
    }
}

/// Same shape rule as the `session.execute` origin validation (P1): the
/// plugin namespace only, `[a-zA-Z0-9._-]{1,128}` after the prefix.
pub(crate) fn plugin_task_origin(plugin: &str) -> Result<String, PluginTaskError> {
    let valid = !plugin.is_empty()
        && plugin.len() <= 128
        && plugin
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !valid {
        return Err(PluginTaskError::InvalidParams(format!(
            "invalid plugin identity `{plugin}`"
        )));
    }
    Ok(format!("plugin:{plugin}"))
}

/// WI-257: per-run cap on pending (queued, not-yet-started) tasks. Beyond this
/// a continuation run is rejected with `QUEUE_FULL` instead of piling up.
pub const PLUGIN_TASK_QUEUE_CAP: usize = 8;

/// WI-257: outcome of `plugin_task_run`. A fresh/idle run starts a turn
/// (`queued:false`, receiver from execute); a busy continuation is queued into
/// the session inbox (`queued:true`, receiver from the run's live tap so the
/// caller still gets the queued task's events when the driver claims it).
pub struct PluginTaskRun {
    pub run_id: String,
    /// Event receiver to relay into a subscription. `None` only when a queued
    /// run has no live tap (caller falls back to `pluginTask.subscribe`).
    pub receiver: Option<Receiver<Value>>,
    pub queued: bool,
    /// 1-based position in the pending queue (queued runs only).
    pub queue_position: Option<u32>,
    /// Inbox message id of the queued task (queued runs only); `cancel` uses it.
    pub queue_id: Option<String>,
}

/// WI-257: outcome of `plugin_task_cancel` — whether a live turn was cancelled
/// plus how many queued (not-yet-started) tasks were withdrawn.
pub struct PluginTaskCancel {
    pub cancelled: bool,
    pub cancelled_queued: usize,
}

impl HostRuntime {
    /// Ownership gate: the run's durable origin stamp must equal exactly
    /// this plugin's origin. A row with a different origin (another plugin,
    /// a scheduled run, a user chat) is FORBIDDEN — not NOT_FOUND — because
    /// the handle itself is valid; leaking existence across owners is fine,
    /// leaking access is not.
    fn plugin_task_owned(&self, plugin: &str, run_id: &str) -> Result<(), PluginTaskError> {
        let origin = plugin_task_origin(plugin)?;
        let inner = self.inner.blocking_lock();
        let runtime = inner.as_ref().ok_or_else(|| {
            PluginTaskError::Host(anyhow::anyhow!("runtime not initialized"))
        })?;
        match runtime.host_store.get(run_id) {
            Some(row) if row.origin.as_deref() == Some(origin.as_str()) => Ok(()),
            Some(_) => Err(PluginTaskError::Forbidden(format!(
                "run `{run_id}` is not owned by plugin `{plugin}`"
            ))),
            None => Err(PluginTaskError::NotFound(format!("unknown run `{run_id}`"))),
        }
    }

    /// Start (or continue) a plugin task. Returns the run handle plus the
    /// per-run event broadcast; the protocol layer relays it as a
    /// subscription. A fresh run's origin is stamped **synchronously before
    /// execute** (the stamp is an upsert), so ownership checks never race the
    /// async projection task — execute's own creation-time stamp then sees
    /// the row and no-ops, while its unconditional agent stamp still lands.
    #[allow(clippy::too_many_arguments)]
    pub fn plugin_task_run(
        &self,
        plugin: String,
        task: String,
        run_id: Option<String>,
        permission_preset: Option<String>,
        agent: Option<String>,
        agent_preset: Option<String>,
        client_request_id: Option<String>,
    ) -> Result<PluginTaskRun, PluginTaskError> {
        let origin = plugin_task_origin(&plugin)?;
        if task.trim().is_empty() {
            return Err(PluginTaskError::InvalidParams("task must not be empty".into()));
        }
        let (run_id, is_continuation) = match run_id {
            Some(id) => {
                // Continuation: the durable stamp is the authority.
                self.plugin_task_owned(&plugin, &id)?;
                (id, true)
            }
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                let inner = self.inner.blocking_lock();
                let runtime = inner.as_ref().ok_or_else(|| {
                    PluginTaskError::Host(anyhow::anyhow!("runtime not initialized"))
                })?;
                runtime
                    .host_store
                    .stamp_session_origin(&id, &origin)
                    .map_err(|e| {
                        PluginTaskError::Host(anyhow::anyhow!("stamp task origin failed: {e}"))
                    })?;
                (id, false)
            }
        };
        // WI-257: a busy continuation queues into the session inbox instead of
        // hitting the single-input-slot SESSION_BUSY. The active execute's round
        // loop claims the queued message as a consecutive turn on the SAME
        // broadcast, so events keep flowing. If the turn just ended (agent gone
        // from the registry), try_queue_task returns None and we fall through to
        // a normal execute (fresh turn, or SESSION_BUSY if the guard hasn't
        // dropped yet — no worse than before).
        if is_continuation && self.is_session_running(&run_id) {
            if let Some(queued) = self.try_queue_task(&run_id, &task)? {
                return Ok(queued);
            }
        }
        let receiver = self.execute(
            task,
            Some(run_id.clone()),
            None,
            agent,
            None,
            agent_preset,
            permission_preset,
            client_request_id,
            Some(origin),
        )?;
        // WI-256: retain a live tap of this turn's broadcast so a rebuilt
        // plugin frame can re-subscribe mid-turn (`pluginTask.subscribe`).
        // The tap is never consumed; resubscribe() starts at the current
        // tail, which is exactly the reconnect semantics. Overwrites any
        // stale tap from a previous turn of the same run.
        self.task_event_taps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(run_id.clone(), receiver.resubscribe());
        Ok(PluginTaskRun {
            run_id,
            receiver: Some(receiver),
            queued: false,
            queue_position: None,
            queue_id: None,
        })
    }

    /// WI-257: queue a task into a busy run's inbox (NextTurn), atomically
    /// checking the per-run cap under the same inner lock. Returns `None` when
    /// the session has no live agent (turn ended) so the caller falls back to a
    /// normal execute; `Err(QueueFull)` when the cap is reached. On success the
    /// returned outcome carries a receiver resubscribed from the run's live tap
    /// (same broadcast as the active turn), so the queued task's events reach
    /// the caller once the driver claims it.
    fn try_queue_task(
        &self,
        run_id: &str,
        task: &str,
    ) -> Result<Option<PluginTaskRun>, PluginTaskError> {
        let outcome = {
            let inner = self.inner.blocking_lock();
            let Some(inner) = inner.as_ref() else {
                return Ok(None);
            };
            let Some(agent) = inner
                .agent
                .registry()
                .get(&starriver_kernel::session::SessionId(run_id.to_string()))
            else {
                return Ok(None);
            };
            let depth = agent.pending_messages().next_turn.len();
            if depth >= PLUGIN_TASK_QUEUE_CAP {
                return Err(PluginTaskError::QueueFull(depth));
            }
            // Same admission as queue_add: resolve markdown image refs into
            // real Image blocks so a queued task keeps its images.
            let id = format!("queue-{}", uuid::Uuid::new_v4());
            let store = crate::attachments::open_attachment_store();
            let (_stripped, content) = crate::attachments::extract_image_blocks(task, &store);
            agent.send(
                starriver_kernel::llm::Message {
                    id: starriver_kernel::llm::MessageId(id.clone()),
                    role: starriver_kernel::llm::MessageRole::User,
                    content,
                    source: starriver_kernel::llm::MessageSource::user(),
                },
                starriver_kernel::agent::InboxTarget::NextTurn,
                false,
            );
            let position = (depth + 1) as u32;
            // Release the inner lock before touching the tap map.
            drop(inner);
            let tap_rx = self
                .task_event_taps
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(run_id)
                .map(|tap| tap.resubscribe());
            PluginTaskRun {
                run_id: run_id.to_string(),
                receiver: tap_rx,
                queued: true,
                queue_position: Some(position),
                queue_id: Some(id),
            }
        };
        Ok(Some(outcome))
    }

    /// WI-256: re-attach to a run's live event stream after the plugin frame
    /// was rebuilt (tab switch). Returns `(active, receiver)`:
    /// - turn still running and a tap exists → a fresh receiver (live events
    ///   only; events missed while detached are reconciled by the caller via
    ///   `plugin_task_messages` + `plugin_task_pending_approvals` — both
    ///   durable/authoritative, so recovery loses nothing);
    /// - turn ended / no tap → `(false, None)`, a normal state, not an error.
    /// The new subscription's seq restarts at 1 — seq is per-subscription and
    /// must never be compared across subscriptions.
    pub fn plugin_task_subscribe(
        &self,
        plugin: String,
        run_id: String,
    ) -> Result<(bool, Option<Receiver<Value>>), PluginTaskError> {
        self.plugin_task_owned(&plugin, &run_id)?;
        if !self.is_session_running(&run_id) {
            self.task_event_taps
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&run_id);
            return Ok((false, None));
        }
        let mut taps = self.task_event_taps.lock().unwrap_or_else(|e| e.into_inner());
        match taps.get_mut(&run_id) {
            Some(tap) => Ok((true, Some(tap.resubscribe()))),
            None => Ok((false, None)),
        }
    }

    /// WI-256: drop taps whose turn channel has closed (bounded memory: a
    /// retained receiver keeps the broadcast buffer alive). `try_recv` on a
    /// never-consumed tap is harmless — its read position is irrelevant,
    /// resubscribe always starts at the sender's tail.
    fn prune_closed_task_taps(&self) {
        let mut taps = self.task_event_taps.lock().unwrap_or_else(|e| e.into_inner());
        taps.retain(|_, tap| {
            !matches!(
                tap.try_recv(),
                Err(tokio::sync::broadcast::error::TryRecvError::Closed)
            )
        });
    }

    /// Block until the run's turn ends (or the deadline passes). Same
    /// semantics as `session.waitTurn`, ownership-gated.
    pub fn plugin_task_wait(
        &self,
        plugin: String,
        run_id: String,
        timeout_ms: Option<u64>,
    ) -> Result<WaitTurnOutcome, PluginTaskError> {
        self.plugin_task_owned(&plugin, &run_id)?;
        // Default 300s, hard cap 1h — mirrors session.waitTurn.
        let ms = timeout_ms.unwrap_or(300_000).min(3_600_000);
        Ok(self.wait_turn(&run_id, std::time::Duration::from_millis(ms)))
    }

    /// Read the run's message history. Always the paged shape
    /// `(messages, total, has_more)`; without `limit`, full history.
    pub fn plugin_task_messages(
        &self,
        plugin: String,
        run_id: String,
        limit: Option<usize>,
        before: Option<u64>,
    ) -> Result<(Vec<ChatMessage>, usize, bool), PluginTaskError> {
        self.plugin_task_owned(&plugin, &run_id)?;
        Ok(match limit {
            Some(limit) => self.get_session_messages_paged(run_id, before, limit.max(1)),
            None => {
                let messages = self.get_session_messages(run_id);
                let total = messages.len();
                (messages, total, false)
            }
        })
    }

    /// Cancel the run's active turn. `false` when nothing was running.
    pub fn plugin_task_cancel(
        &self,
        plugin: String,
        run_id: String,
    ) -> Result<PluginTaskCancel, PluginTaskError> {
        self.plugin_task_owned(&plugin, &run_id)?;
        // WI-257: withdraw queued (not-yet-started) tasks first. A plugin run's
        // inbox only ever holds this plugin's queued tasks, so clearing every
        // NextTurn message is safe. Already-claimed messages are part of the
        // live turn and fall to the cancel below.
        let cancelled_queued = {
            let inner = self.inner.blocking_lock();
            match inner.as_ref().and_then(|inner| {
                inner
                    .agent
                    .registry()
                    .get(&starriver_kernel::session::SessionId(run_id.clone()))
            }) {
                Some(agent) => {
                    let ids: Vec<String> = agent
                        .pending_messages()
                        .next_turn
                        .iter()
                        .map(|m| m.id.0.clone())
                        .collect();
                    let mut n = 0;
                    for id in ids {
                        if agent.pending_remove(&id) {
                            n += 1;
                        }
                    }
                    n
                }
                None => 0,
            }
        };
        let cancelled = self.cancel(run_id);
        Ok(PluginTaskCancel {
            cancelled,
            cancelled_queued,
        })
    }

    /// Answer the run's pending approval request. `false` when no approval
    /// is pending (the protocol layer surfaces APPROVAL_NOT_PENDING).
    pub fn plugin_task_approve(
        &self,
        plugin: String,
        run_id: String,
        allowed: bool,
        remember: Option<bool>,
    ) -> Result<bool, PluginTaskError> {
        self.plugin_task_owned(&plugin, &run_id)?;
        Ok(self.approve(run_id, allowed, remember))
    }

    /// WI-256: the run's pending approvals, ownership-gated read-only
    /// projection. A rebuilt plugin frame re-renders its lost approval
    /// cards from this — the decision itself still goes through
    /// [`Self::plugin_task_approve`] (host arbitrates, plugins present).
    /// Empty vec is a normal state (nothing waiting).
    pub fn plugin_task_pending_approvals(
        &self,
        plugin: String,
        run_id: String,
    ) -> Result<Vec<crate::approval_bridge::PendingApprovalInfo>, PluginTaskError> {
        self.plugin_task_owned(&plugin, &run_id)?;
        let inner = self.inner.blocking_lock();
        let Some(inner) = inner.as_ref() else {
            return Ok(Vec::new());
        };
        Ok(inner.agent.approval_bridge.pending_for_session(&run_id))
    }

    /// Audit list: every retained run owned by this plugin (newest first,
    /// the same ordering as `session.list`). Explicit enumeration — the
    /// chat surfaces never show these.
    pub fn plugin_task_list(&self, plugin: String) -> Result<Vec<SessionInfo>, PluginTaskError> {
        let origin = plugin_task_origin(&plugin)?;
        // WI-256: piggyback tap GC on the audit-list path (bounded memory).
        self.prune_closed_task_taps();
        Ok(self
            .list_sessions(None)
            .into_iter()
            .filter(|s| s.origin.as_deref() == Some(origin.as_str()))
            .collect())
    }

    /// WI-257: number of queued (not-yet-started) tasks pending for a run.
    /// Reads the live agent inbox; 0 when the session has no live agent.
    pub fn plugin_task_queued_count(&self, run_id: &str) -> usize {
        let inner = self.inner.blocking_lock();
        inner
            .as_ref()
            .and_then(|inner| {
                inner
                    .agent
                    .registry()
                    .get(&starriver_kernel::session::SessionId(run_id.to_string()))
            })
            .map(|agent| agent.pending_messages().next_turn.len())
            .unwrap_or(0)
    }

    /// Chat-surface visibility predicate: whether a session id belongs to
    /// ANY plugin's task runs. `sessions.running` filters with this so the
    /// sidebar's running-poll never sees hidden runs (otherwise it would
    /// refresh the session list every 3s chasing a row that never appears).
    pub fn is_plugin_task_session(&self, session_id: &str) -> bool {
        let inner = self.inner.blocking_lock();
        inner.as_ref().is_some_and(|runtime| {
            runtime
                .host_store
                .get(session_id)
                .and_then(|row| row.origin)
                .is_some_and(|origin| origin.starts_with("plugin:"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_shape_matches_execute_validation() {
        assert_eq!(plugin_task_origin("starpaper").unwrap(), "plugin:starpaper");
        assert!(plugin_task_origin("a.b_c-d123").is_ok());
        assert!(plugin_task_origin("").is_err());
        assert!(plugin_task_origin("has space").is_err());
        assert!(plugin_task_origin("斜杠/名").is_err());
        assert!(plugin_task_origin(&"x".repeat(129)).is_err());
        assert!(plugin_task_origin(&"x".repeat(128)).is_ok());
    }

    #[test]
    fn error_display_is_message_only() {
        let e = PluginTaskError::Forbidden("run `r` is not owned by plugin `p`".into());
        assert_eq!(e.to_string(), "run `r` is not owned by plugin `p`");
        let e = PluginTaskError::Host(anyhow::anyhow!("SESSION_BUSY: r"));
        assert_eq!(e.to_string(), "SESSION_BUSY: r");
    }

    /// WI-256: the live-reconnect tap. While a turn is running, subscribe
    /// hands back a fresh receiver that sees subsequent events; once the turn
    /// leaves the running set, subscribe reports inactive and drops the tap;
    /// prune GCs taps whose broadcast channel has closed.
    #[test]
    fn subscribe_reconnects_live_turn_and_prunes_closed_taps() {
        crate::testutil::with_temp_home(|home| {
            std::fs::create_dir_all(home.join(".starriver")).unwrap();
            let rt = HostRuntime::new(None).expect("runtime constructs");
            let run_id = "run-live".to_string();
            // Stamp ownership so the gate passes, and simulate an active turn.
            {
                let inner = rt.inner.blocking_lock();
                let runtime = inner.as_ref().expect("inner");
                runtime
                    .host_store
                    .stamp_session_origin(&run_id, "plugin:demo")
                    .expect("stamp");
            }
            rt.running_sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(run_id.clone());
            let (tx, rx) = tokio::sync::broadcast::channel::<Value>(16);
            rt.task_event_taps
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(run_id.clone(), rx);

            // Live turn → active + a receiver that sees events sent afterwards.
            let (active, receiver) = rt
                .plugin_task_subscribe("demo".into(), run_id.clone())
                .expect("subscribe");
            assert!(active);
            let mut receiver = receiver.expect("live receiver");
            tx.send(serde_json::json!({ "type": "token", "text": "hi" }))
                .expect("send");
            let got = receiver.try_recv().expect("event");
            assert_eq!(got["type"], "token");

            // Turn ends → inactive, no receiver, tap removed.
            rt.running_sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&run_id);
            let (active, receiver) = rt
                .plugin_task_subscribe("demo".into(), run_id.clone())
                .expect("subscribe ended");
            assert!(!active);
            assert!(receiver.is_none());
            assert!(
                !rt.task_event_taps.lock().unwrap().contains_key(&run_id),
                "ended-turn subscribe must drop the tap"
            );

            // Prune GCs a closed channel but keeps a live one.
            let (live_tx, live_rx) = tokio::sync::broadcast::channel::<Value>(16);
            let (dead_tx, dead_rx) = tokio::sync::broadcast::channel::<Value>(16);
            {
                let mut taps = rt.task_event_taps.lock().unwrap();
                taps.insert("live".into(), live_rx);
                taps.insert("dead".into(), dead_rx);
            }
            drop(dead_tx); // close the dead channel (buffer empty)
            rt.prune_closed_task_taps();
            let taps = rt.task_event_taps.lock().unwrap();
            assert!(taps.contains_key("live"), "live tap must survive prune");
            assert!(!taps.contains_key("dead"), "closed tap must be GC'd");
            drop(live_tx);
        });
    }

    /// WI-257: a minimal agent with a REAL durable inbox so the queue path
    /// (send NextTurn / pending_messages / pending_remove) is exercised against
    /// the same kernel machinery the live driver uses.
    struct QueueAgent {
        id: starriver_kernel::session::SessionId,
        session: starriver_kernel::session::Session,
        ctx: cordis_rslite::Context,
        inbox: std::sync::Mutex<starriver_kernel::agent::Inbox>,
    }
    impl starriver_kernel::agent::Agent for QueueAgent {
        fn id(&self) -> &starriver_kernel::session::SessionId { &self.id }
        fn options(&self) -> &starriver_kernel::agent::AgentOptions {
            static O: std::sync::OnceLock<starriver_kernel::agent::AgentOptions> =
                std::sync::OnceLock::new();
            O.get_or_init(starriver_kernel::agent::AgentOptions::default)
        }
        fn session(&self) -> &starriver_kernel::session::Session { &self.session }
        fn status(&self) -> starriver_kernel::agent::AgentStatus {
            starriver_kernel::agent::AgentStatus::Running
        }
        fn ctx(&self) -> &cordis_rslite::Context { &self.ctx }
        fn followup(&self, _: starriver_kernel::llm::Message) {}
        fn steer(&self, _: starriver_kernel::llm::Message) {}
        fn inject(&self, _: starriver_kernel::llm::Message) {}
        fn send(
            &self,
            message: starriver_kernel::llm::Message,
            target: starriver_kernel::agent::InboxTarget,
            _wakeup: bool,
        ) {
            self.inbox.lock().unwrap().append(target, message);
        }
        fn cancel(
            &self,
            _: starriver_kernel::agent::AgentCancelCause,
            _: bool,
        ) -> bool {
            false
        }
        fn when_idle(&self) -> cordis_rslite::BoxFuture<()> { Box::pin(async {}) }
        fn pending_messages(&self) -> starriver_kernel::agent::PendingMessages {
            let inbox = self.inbox.lock().unwrap();
            starriver_kernel::agent::PendingMessages {
                next_turn: inbox.next_turn().to_vec(),
                next_step: inbox.next_step().to_vec(),
            }
        }
        fn pending_remove(&self, id: &str) -> bool {
            self.inbox
                .lock()
                .unwrap()
                .remove(&starriver_kernel::llm::MessageId(id.to_string()))
        }
    }

    /// WI-257: busy continuation queues (no SESSION_BUSY), positions increment,
    /// cap → QUEUE_FULL, cancel withdraws the queue, queuedCount tracks depth.
    #[test]
    fn busy_continuation_queues_with_cap_and_cancel() {
        crate::testutil::with_temp_home(|home| {
            std::fs::create_dir_all(home.join(".starriver")).unwrap();
            let rt = HostRuntime::new(None).expect("runtime constructs");
            let run_id = "run-q".to_string();
            let sid = starriver_kernel::session::SessionId(run_id.clone());
            // Ownership stamp + a live agent with a real inbox + running slot + tap.
            {
                let inner = rt.inner.blocking_lock();
                let inner = inner.as_ref().expect("inner");
                inner
                    .host_store
                    .stamp_session_origin(&run_id, "plugin:demo")
                    .expect("stamp");
                let bus = cordis_rslite::EventBus::new();
                let session = starriver_kernel::session::Session::new(sid.clone(), bus.clone());
                let agent = std::sync::Arc::new(QueueAgent {
                    id: sid.clone(),
                    session: session.clone(),
                    ctx: cordis_rslite::Context::new().with_event_bus(&bus),
                    inbox: std::sync::Mutex::new(starriver_kernel::agent::Inbox::new(
                        session,
                        starriver_kernel::agent::InboxNotifications::silent(),
                    )),
                });
                inner.agent.registry().register(agent).expect("register");
            }
            rt.running_sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(run_id.clone());
            let (tx, rx) = tokio::sync::broadcast::channel::<Value>(16);
            rt.task_event_taps
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(run_id.clone(), rx);

            // First continuation queues at position 1 (not SESSION_BUSY).
            let r1 = rt
                .plugin_task_run("demo".into(), "second task".into(), Some(run_id.clone()), None, None, None, None)
                .expect("queue 1");
            assert!(r1.queued);
            assert_eq!(r1.queue_position, Some(1));
            assert!(r1.queue_id.is_some());
            assert!(r1.receiver.is_some(), "queued run relays the live tap");
            assert_eq!(rt.plugin_task_queued_count(&run_id), 1);

            // Fill to the cap; positions increment.
            for i in 2..=PLUGIN_TASK_QUEUE_CAP {
                let r = rt
                    .plugin_task_run("demo".into(), format!("task {i}"), Some(run_id.clone()), None, None, None, None)
                    .expect("queue n");
                assert_eq!(r.queue_position, Some(i as u32));
            }
            assert_eq!(rt.plugin_task_queued_count(&run_id), PLUGIN_TASK_QUEUE_CAP);

            // One past the cap → QUEUE_FULL.
            let err = rt
                .plugin_task_run("demo".into(), "overflow".into(), Some(run_id.clone()), None, None, None, None)
                .err()
                .expect("overflow must fail");
            assert!(matches!(err, PluginTaskError::QueueFull(d) if d == PLUGIN_TASK_QUEUE_CAP));

            // Cancel withdraws every queued task.
            let c = rt
                .plugin_task_cancel("demo".into(), run_id.clone())
                .expect("cancel");
            assert_eq!(c.cancelled_queued, PLUGIN_TASK_QUEUE_CAP);
            assert_eq!(rt.plugin_task_queued_count(&run_id), 0);

            // Cross-plugin queue is still FORBIDDEN.
            let err = rt
                .plugin_task_run("other".into(), "steal".into(), Some(run_id.clone()), None, None, None, None)
                .err()
                .expect("cross-plugin must fail");
            assert!(matches!(err, PluginTaskError::Forbidden(_)));
            drop(tx);
        });
    }
}