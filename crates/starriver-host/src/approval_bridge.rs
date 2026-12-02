//! Host-side approval answerer: listens on `approval/request`, resolves the
//! pending oneshot when the UI responds. UI-agnostic: any channel can call
//! `respond` / the legacy `approve` entry.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use cordis_rslite::EventBus;
use starriver_kernel::approval::{ApprovalOutcome, ApprovalRequestEvent};
use starriver_kernel::json::JsonValue;
use starriver_kernel::session::SessionId;
use tokio::sync::oneshot;

use starriver_kernel::agent::AgentRegistry;

/// How many recent resolutions to remember for late-responder arbitration.
const RESOLUTION_HISTORY: usize = 256;

/// Decision arriving from the UI channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Allow { remember: bool },
    Reject,
    Cancel,
}

impl ApprovalDecision {
    pub fn to_outcome(self) -> ApprovalOutcome {
        match self {
            ApprovalDecision::Allow { remember: true } => ApprovalOutcome::AllowedSimilar,
            ApprovalDecision::Allow { remember: false } => ApprovalOutcome::AllowedOnce,
            ApprovalDecision::Reject => ApprovalOutcome::Rejected,
            ApprovalDecision::Cancel => ApprovalOutcome::Cancelled,
        }
    }

    /// UI-channel tag for the protocol surface.
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalDecision::Allow { remember: true } => "allow-remember",
            ApprovalDecision::Allow { remember: false } => "allow",
            ApprovalDecision::Reject => "reject",
            ApprovalDecision::Cancel => "cancel",
        }
    }
}

struct Pending {
    tx: oneshot::Sender<ApprovalDecision>,
    /// WI-256: read-only metadata captured at claim time, so a rebuilt
    /// plugin frame can re-render the exact approval card it lost.
    info: PendingApprovalInfo,
}

/// WI-256: read-only projection of one pending approval, surfaced through
/// `pluginTask.pendingApprovals` (ownership-gated). The decision channel
/// (`tx`) never leaves the bridge — plugins present, the host arbitrates.
#[derive(Debug, Clone)]
pub struct PendingApprovalInfo {
    pub request_id: String,
    pub session_id: String,
    pub tool_name: String,
    pub call_id: Option<String>,
    pub reason: Option<String>,
    /// Tool arguments as JSON text (same normalization as the approval/asked
    /// audit event), capped at [`ARGUMENTS_PROJECTION_CAP`].
    pub arguments: Option<String>,
    /// True when `arguments` was truncated for the projection; the full
    /// arguments remain in the persisted approval/asked audit event.
    pub arguments_truncated: bool,
    /// Claim time, milliseconds since epoch.
    pub asked_at: u64,
}

/// Projection cap for one approval's arguments (the audit event keeps all).
const ARGUMENTS_PROJECTION_CAP: usize = 16 * 1024;

pub struct ApprovalBridge {
    registry: Arc<dyn AgentRegistry>,
    pending: Arc<Mutex<HashMap<String, Pending>>>,
    session_latest: Arc<Mutex<HashMap<String, String>>>,
    /// Recently resolved requests (first-wins arbitration record, WI-16):
    /// lets a late second responder learn the final decision.
    resolved: Arc<Mutex<VecDeque<(String, ApprovalDecision)>>>,
}

/// Await a pending decision. Approvals wait indefinitely (reference
/// parity): only an actual decision or the client channel dropping
/// (requester gone) settles the request — never a clock.
async fn await_decision(rx: oneshot::Receiver<ApprovalDecision>) -> ApprovalOutcome {
    match rx.await {
        Ok(decision) => decision.to_outcome(),
        Err(_) => ApprovalOutcome::Cancelled,
    }
}

impl ApprovalBridge {
    pub fn new(registry: Arc<dyn AgentRegistry>) -> Self {
        Self {
            registry,
            pending: Arc::new(Mutex::new(HashMap::new())),
            session_latest: Arc::new(Mutex::new(HashMap::new())),
            resolved: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// The latest approval request id seen for a session (pending or
    /// already resolved).
    pub fn session_latest_request(&self, session_id: &str) -> Option<String> {
        self.session_latest.lock().unwrap().get(session_id).cloned()
    }

    /// Final decision recorded for an already-resolved request (WI-16
    /// multi-UI arbitration): the first responder wins; late responders can
    /// be told what actually happened instead of a bare "not pending".
    pub fn resolution_of(&self, request_id: &str) -> Option<ApprovalDecision> {
        self.resolved
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(id, _)| id == request_id)
            .map(|(_, decision)| *decision)
    }

    /// WI-256: pending approvals for one session, oldest first. Read-only
    /// clone projection — the oneshot senders stay inside the bridge, so
    /// querying can never resolve or disturb a waiting request.
    pub fn pending_for_session(&self, session_id: &str) -> Vec<PendingApprovalInfo> {
        let mut infos: Vec<PendingApprovalInfo> = self
            .pending
            .lock()
            .unwrap()
            .values()
            .filter(|p| p.info.session_id == session_id)
            .map(|p| p.info.clone())
            .collect();
        infos.sort_by_key(|i| i.asked_at);
        infos
    }

    pub fn register(&self, bus: &EventBus) -> cordis_rslite::EffectHandle {
        let pending = Arc::clone(&self.pending);
        let session_latest = Arc::clone(&self.session_latest);
        let registry = Arc::clone(&self.registry);
        bus.on_waterfall::<ApprovalRequestEvent, _>(move |event, _next| {
            let pending = Arc::clone(&pending);
            let session_latest = Arc::clone(&session_latest);
            let registry = Arc::clone(&registry);
            Box::pin(async move {
                let req = event.req.clone();
                if req.signal.as_ref().is_some_and(|s| s.is_cancelled()) {
                    return Ok(ApprovalOutcome::Cancelled);
                }
                let Some(agent) = registry.get(&SessionId(req.agent_id.clone())) else {
                    return Ok(ApprovalOutcome::Unavailable);
                };
                // Find the newest unmatched approval/asked for this call
                // (-aligned: the audit pair is appended by the service).
                let events = agent.session().events();
                let claimed: std::collections::HashSet<String> =
                    pending.lock().unwrap().keys().cloned().collect();
                let mut decided = std::collections::HashSet::new();
                let mut approval_id = None;
                for event in events.iter().rev() {
                    match event.event_type.as_str() {
                        "approval/decided" => {
                            if let Some(id) = event.data.as_str_at("id") {
                                decided.insert(id.to_string());
                            }
                        }
                        "approval/asked" => {
                            let id = event.data.as_str_at("id").unwrap_or_default().to_string();
                            if decided.contains(&id) || claimed.contains(&id) {
                                continue;
                            }
                            // BUG-24: the audit pair belongs to THIS call —
                            // match the callId by value (both-absent still
                            // pairs), not by mere presence. A presence-only
                            // comparison let one call's request claim a
                            // different call's pending slot under parallel
                            // tool calls.
                            let event_call = event.data.get("callId").and_then(JsonValue::as_str);
                            let call_matches = match req.call_id.as_deref() {
                                Some(call) => event_call == Some(call),
                                None => event_call.is_none(),
                            };
                            if !call_matches {
                                continue;
                            }
                            approval_id = Some(id);
                            break;
                        }
                        _ => {}
                    }
                }
                let Some(id) = approval_id else {
                    return Ok(ApprovalOutcome::Unavailable);
                };
                let (tx, rx) = oneshot::channel();
                // WI-256: capture the card metadata while `req` is in scope —
                // a rebuilt plugin frame re-renders from this projection.
                // Arguments normalize exactly like the approval/asked audit
                // event (erased Value → JsonValue → JSON text).
                let (arguments, arguments_truncated) = match &req.arguments {
                    Some(value) => match JsonValue::from_value(value)
                        .ok()
                        .and_then(|json| json.to_json_string().ok())
                    {
                        Some(text) if text.len() > ARGUMENTS_PROJECTION_CAP => {
                            let mut cut = ARGUMENTS_PROJECTION_CAP;
                            while !text.is_char_boundary(cut) {
                                cut -= 1;
                            }
                            (Some(text[..cut].to_string()), true)
                        }
                        Some(text) => (Some(text), false),
                        None => (None, false),
                    },
                    None => (None, false),
                };
                let info = PendingApprovalInfo {
                    request_id: id.clone(),
                    session_id: req.agent_id.clone(),
                    tool_name: req.tool_name.clone(),
                    call_id: req.call_id.clone(),
                    reason: req.reason.clone(),
                    arguments,
                    arguments_truncated,
                    asked_at: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or_default(),
                };
                pending.lock().unwrap().insert(id.clone(), Pending { tx, info });
                session_latest
                    .lock()
                    .unwrap()
                    .insert(req.agent_id.clone(), id.clone());
                let outcome = await_decision(rx).await;
                // The first-wins arbitration record is appended by `respond`
                // itself, so every resolution path (protocol client, legacy
                // approve, direct respond) is covered exactly once.
                pending.lock().unwrap().remove(&id);
                Ok(outcome)
            })
        })
    }

    /// Legacy entry: resolves the latest pending request for a session.
    pub fn approve(&self, session_id: &str, allowed: bool, remember: bool) -> bool {
        let id = self.session_latest.lock().unwrap().get(session_id).cloned();
        let Some(id) = id else { return false };
        let decision = if allowed {
            ApprovalDecision::Allow { remember }
        } else {
            ApprovalDecision::Reject
        };
        self.respond(&id, decision)
    }

    pub fn respond(&self, request_id: &str, decision: ApprovalDecision) -> bool {
        let Some(pending) = self.pending.lock().unwrap().remove(request_id) else {
            return false;
        };
        // First-wins arbitration record (bounded): recorded at the single
        // point where a decision wins, so late responders can be told what
        // actually happened regardless of which channel resolved the request.
        {
            let mut resolved = self.resolved.lock().unwrap();
            if resolved.len() >= RESOLUTION_HISTORY {
                resolved.pop_front();
            }
            resolved.push_back((request_id.to_string(), decision));
        }
        let _ = pending.tx.send(decision);
        true
    }

    /// WI-250: resolve the session's pending approval (if any) as
    /// `Cancelled`. Used by `session.setPermissionPreset`: a preset switch
    /// supersedes a still-waiting ask, and the agent retries the call under
    /// the NEW policy (bypass re-runs silently allowed, manual re-asks)
    /// instead of the switch dangling behind a decision nobody can make.
    /// False when the session has no resolvable pending request.
    pub fn cancel_session_pending(&self, session_id: &str) -> bool {
        let id = self.session_latest.lock().unwrap().get(session_id).cloned();
        let Some(id) = id else { return false };
        self.respond(&id, ApprovalDecision::Cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_maps_to_outcome() {
        assert_eq!(
            ApprovalDecision::Allow { remember: true }.to_outcome(),
            ApprovalOutcome::AllowedSimilar
        );
        assert_eq!(
            ApprovalDecision::Allow { remember: false }.to_outcome(),
            ApprovalOutcome::AllowedOnce
        );
        assert_eq!(
            ApprovalDecision::Reject.to_outcome(),
            ApprovalOutcome::Rejected
        );
        assert_eq!(
            ApprovalDecision::Cancel.to_outcome(),
            ApprovalOutcome::Cancelled
        );
    }

    #[test]
    fn respond_unknown_request_id_is_noop() {
        let registry: Arc<dyn AgentRegistry> =
            Arc::new(starriver_agent_loop::registry::InMemoryAgentRegistry::new());
        let bridge = ApprovalBridge::new(registry);
        assert!(!bridge.respond("missing", ApprovalDecision::Reject));
    }

    #[test]
    fn approve_without_pending_request_is_noop() {
        let registry: Arc<dyn AgentRegistry> =
            Arc::new(starriver_agent_loop::registry::InMemoryAgentRegistry::new());
        let bridge = ApprovalBridge::new(registry);
        assert!(!bridge.approve("s1", true, false));
    }

    fn empty_bridge() -> ApprovalBridge {
        let registry: Arc<dyn AgentRegistry> =
            Arc::new(starriver_agent_loop::registry::InMemoryAgentRegistry::new());
        ApprovalBridge::new(registry)
    }

    /// WI-256: test constructor for a pending slot with card metadata.
    fn pending_slot(
        tx: oneshot::Sender<ApprovalDecision>,
        request_id: &str,
        session_id: &str,
    ) -> Pending {
        Pending {
            tx,
            info: PendingApprovalInfo {
                request_id: request_id.into(),
                session_id: session_id.into(),
                tool_name: "bash".into(),
                call_id: Some("call-1".into()),
                reason: Some("needs network".into()),
                arguments: Some("{\"command\":\"ls\"}".into()),
                arguments_truncated: false,
                asked_at: 1_000,
            },
        }
    }

    // ── wait semantics: a decision wins, a dropped channel cancels, no clock ──

    #[tokio::test]
    async fn answer_wins() {
        let (tx, rx) = oneshot::channel::<ApprovalDecision>();
        tx.send(ApprovalDecision::Allow { remember: false })
            .unwrap();
        let outcome = await_decision(rx).await;
        assert_eq!(outcome, ApprovalOutcome::AllowedOnce);
    }

    #[tokio::test]
    async fn dropped_channel_cancels() {
        let (tx, rx) = oneshot::channel::<ApprovalDecision>();
        drop(tx);
        let outcome = await_decision(rx).await;
        assert_eq!(outcome, ApprovalOutcome::Cancelled);
    }

    // ── WI-16: multi-UI first-wins arbitration ──

    #[test]
    fn first_resolution_wins_and_is_remembered() {
        let bridge = empty_bridge();
        let (tx, rx) = oneshot::channel::<ApprovalDecision>();
        bridge
            .pending
            .lock()
            .unwrap()
            .insert("ap-1".into(), pending_slot(tx, "ap-1", "s1"));
        assert!(bridge.respond("ap-1", ApprovalDecision::Allow { remember: true }));
        assert_eq!(
            rx.blocking_recv(),
            Ok(ApprovalDecision::Allow { remember: true })
        );
        // Second (late) responder loses…
        assert!(!bridge.respond("ap-1", ApprovalDecision::Reject));
        // …but can be told the final decision.
        assert_eq!(
            bridge.resolution_of("ap-1"),
            Some(ApprovalDecision::Allow { remember: true })
        );
        assert_eq!(bridge.resolution_of("unknown"), None);
    }

    // ── WI-250: preset switch supersedes a waiting ask ──

    #[test]
    fn cancel_session_pending_resolves_latest_and_is_idempotent() {
        let bridge = empty_bridge();
        let (tx, rx) = oneshot::channel::<ApprovalDecision>();
        bridge.pending.lock().unwrap().insert("ap-1".into(), pending_slot(tx, "ap-1", "s1"));
        bridge
            .session_latest
            .lock()
            .unwrap()
            .insert("s1".into(), "ap-1".into());
        // The switch finds the session's pending ask and resolves it…
        assert!(bridge.cancel_session_pending("s1"));
        assert_eq!(rx.blocking_recv(), Ok(ApprovalDecision::Cancel));
        assert_eq!(
            bridge.resolution_of("ap-1"),
            Some(ApprovalDecision::Cancel)
        );
        // …and a second switch (or a switch with nothing pending) is a no-op.
        assert!(!bridge.cancel_session_pending("s1"));
        assert!(!bridge.cancel_session_pending("other"));
    }

    // ── WI-256: pending projection for approval-card recovery ──

    #[test]
    fn pending_for_session_projects_filters_and_clears_on_decision() {
        let bridge = empty_bridge();
        let (tx1, _rx1) = oneshot::channel::<ApprovalDecision>();
        let (tx2, _rx2) = oneshot::channel::<ApprovalDecision>();
        let (tx3, _rx3) = oneshot::channel::<ApprovalDecision>();
        {
            let mut pending = bridge.pending.lock().unwrap();
            let mut a = pending_slot(tx1, "ap-1", "s1");
            a.info.asked_at = 2_000;
            let mut b = pending_slot(tx2, "ap-2", "s1");
            b.info.asked_at = 1_000; // older → sorts first
            pending.insert("ap-1".into(), a);
            pending.insert("ap-2".into(), b);
            pending.insert("ap-3".into(), pending_slot(tx3, "ap-3", "s2"));
        }
        let s1 = bridge.pending_for_session("s1");
        assert_eq!(s1.len(), 2);
        assert_eq!(s1[0].request_id, "ap-2", "oldest first");
        assert_eq!(s1[1].request_id, "ap-1");
        assert_eq!(s1[0].tool_name, "bash");
        assert_eq!(s1[0].call_id.as_deref(), Some("call-1"));
        assert_eq!(s1[0].reason.as_deref(), Some("needs network"));
        assert!(s1[0].arguments.is_some());
        assert!(!s1[0].arguments_truncated);
        // Session isolation + empty is a normal state.
        assert_eq!(bridge.pending_for_session("s2").len(), 1);
        assert!(bridge.pending_for_session("nobody").is_empty());
        // A decision removes the slot from the projection (respond path).
        assert!(bridge.respond("ap-2", ApprovalDecision::Reject));
        let after = bridge.pending_for_session("s1");
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].request_id, "ap-1");
    }

    #[tokio::test]
    async fn claim_captures_card_metadata_from_the_request() {
        // End-to-end through the waterfall: the claimed pending slot must
        // carry the request's tool/call/reason/arguments for card recovery.
        use cordis_rslite::BoxFuture;
        use starriver_agent_loop::registry::InMemoryAgentRegistry;
        use starriver_kernel::agent::{
            Agent, AgentCancelCause, AgentOptions, AgentStatus, InboxTarget,
        };
        use starriver_kernel::llm::Message;
        use starriver_kernel::session::{Session, SessionId};

        struct StubAgent {
            id: SessionId,
            options: AgentOptions,
            session: Session,
            ctx: cordis_rslite::Context,
        }
        impl Agent for StubAgent {
            fn id(&self) -> &SessionId { &self.id }
            fn options(&self) -> &AgentOptions { &self.options }
            fn session(&self) -> &Session { &self.session }
            fn status(&self) -> AgentStatus { AgentStatus::Idle }
            fn ctx(&self) -> &cordis_rslite::Context { &self.ctx }
            fn followup(&self, _: Message) {}
            fn steer(&self, _: Message) {}
            fn inject(&self, _: Message) {}
            fn send(&self, _: Message, _: InboxTarget, _: bool) {}
            fn cancel(&self, _: AgentCancelCause, _: bool) -> bool { false }
            fn when_idle(&self) -> BoxFuture<()> { Box::pin(async {}) }
        }

        let bus = EventBus::new();
        let registry: Arc<dyn AgentRegistry> = Arc::new(InMemoryAgentRegistry::new());
        let agent = {
            let inner_bus = EventBus::new();
            let ctx = cordis_rslite::Context::new().with_event_bus(&inner_bus);
            let session = Session::new(SessionId("s1".into()), inner_bus);
            Arc::new(StubAgent {
                id: SessionId("s1".into()),
                options: AgentOptions::default(),
                session,
                ctx,
            })
        };
        let _ = registry.register(agent.clone()).unwrap();
        let mut asked = vec![
            ("id".into(), JsonValue::String("ar-1".into())),
            ("callId".into(), JsonValue::String("call-7".into())),
        ];
        asked.push(("toolName".into(), JsonValue::String("bash".into())));
        agent
            .session()
            .append("approval/asked", JsonValue::Object(asked))
            .unwrap();

        let bridge = ApprovalBridge::new(registry.clone());
        let _handle = bridge.register(&bus);
        let event = Arc::new(ApprovalRequestEvent {
            req: starriver_kernel::approval::ApprovalRequest {
                agent_id: "s1".into(),
                tool_name: "bash".into(),
                call_id: Some("call-7".into()),
                reason: Some("writes outside workspace".into()),
                signal: None,
                arguments: Some(
                    JsonValue::Object(vec![(
                        "command".into(),
                        JsonValue::String("rm -rf /tmp/x".into()),
                    )])
                    .to_value(),
                ),
            },
            signal: None,
        });
        let pending_probe = bridge.pending_for_session("s1");
        assert!(pending_probe.is_empty(), "nothing claimed before the request");
        // Drive the waterfall concurrently so the claim lands while the
        // request is still awaiting its decision.
        let handle = tokio::spawn({
            let bus = bus.clone();
            async move {
                bus.waterfall_scoped(&cordis_rslite::Context::new(), event, || {
                    Box::pin(async { Ok(ApprovalOutcome::Unavailable) })
                })
                .await
                .unwrap()
            }
        });
        // Wait for the claim to appear.
        let mut claimed = Vec::new();
        for _ in 0..200 {
            claimed = bridge.pending_for_session("s1");
            if !claimed.is_empty() { break; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(claimed.len(), 1, "the request must claim its audit pair");
        assert_eq!(claimed[0].request_id, "ar-1");
        assert_eq!(claimed[0].session_id, "s1");
        assert_eq!(claimed[0].tool_name, "bash");
        assert_eq!(claimed[0].call_id.as_deref(), Some("call-7"));
        assert_eq!(claimed[0].reason.as_deref(), Some("writes outside workspace"));
        let args = claimed[0].arguments.as_deref().unwrap();
        assert!(args.contains("rm -rf /tmp/x"), "{args}");
        assert!(!claimed[0].arguments_truncated);
        assert!(claimed[0].asked_at > 0);
        // Resolve and let the waterfall finish; the projection clears.
        assert!(bridge.respond("ar-1", ApprovalDecision::Allow { remember: false }));
        let outcome = handle.await.unwrap();
        assert_eq!(outcome, ApprovalOutcome::AllowedOnce);
        assert!(bridge.pending_for_session("s1").is_empty());
    }

    // ── BUG-24: the audit-pair claim must match the callId VALUE ──

    mod bug24 {
        use super::*;
        use cordis_rslite::BoxFuture;
        use starriver_agent_loop::registry::InMemoryAgentRegistry;
        use starriver_kernel::agent::{
            Agent, AgentCancelCause, AgentOptions, AgentStatus, InboxTarget,
        };
        use starriver_kernel::llm::Message;
        use starriver_kernel::session::{Session, SessionId};

        struct StubAgent {
            id: SessionId,
            options: AgentOptions,
            session: Session,
            ctx: cordis_rslite::Context,
        }

        impl Agent for StubAgent {
            fn id(&self) -> &SessionId {
                &self.id
            }
            fn options(&self) -> &AgentOptions {
                &self.options
            }
            fn session(&self) -> &Session {
                &self.session
            }
            fn status(&self) -> AgentStatus {
                AgentStatus::Idle
            }
            fn ctx(&self) -> &cordis_rslite::Context {
                &self.ctx
            }
            fn followup(&self, _message: Message) {}
            fn steer(&self, _message: Message) {}
            fn inject(&self, _message: Message) {}
            fn send(&self, _message: Message, _target: InboxTarget, _wakeup: bool) {}
            fn cancel(&self, _cause: AgentCancelCause, _keep_inbox: bool) -> bool {
                false
            }
            fn when_idle(&self) -> BoxFuture<()> {
                Box::pin(async {})
            }
        }

        fn asked(id: &str, call_id: Option<&str>) -> JsonValue {
            let mut fields = vec![("id".into(), JsonValue::String(id.into()))];
            if let Some(call) = call_id {
                fields.push(("callId".into(), JsonValue::String(call.into())));
            }
            JsonValue::Object(fields)
        }

        /// A request for call-7 must not claim the pending audit pair of
        /// call-9: with parallel tool calls both pairs are unmatched at the
        /// same time, and the presence-only comparison grabs whichever asked
        /// event is newest — the UI answer then lands on the wrong call's
        /// pending slot.
        #[tokio::test]
        async fn request_claims_only_its_own_callid_audit_pair() {
            let bus = EventBus::new();
            let registry: Arc<dyn AgentRegistry> = Arc::new(InMemoryAgentRegistry::new());
            let agent = {
                let inner_bus = EventBus::new();
                let ctx = cordis_rslite::Context::new().with_event_bus(&inner_bus);
                let session = Session::new(SessionId("s1".into()), inner_bus);
                Arc::new(StubAgent {
                    id: SessionId("s1".into()),
                    options: AgentOptions::default(),
                    session,
                    ctx,
                })
            };
            let _ = registry.register(agent.clone()).unwrap();
            // A different call's still-unmatched audit pair.
            agent
                .session()
                .append("approval/asked", asked("ar-9", Some("call-9")))
                .unwrap();

            let bridge = ApprovalBridge::new(registry.clone());
            let _handle = bridge.register(&bus);

            let event = Arc::new(ApprovalRequestEvent {
                req: starriver_kernel::approval::ApprovalRequest {
                    agent_id: "s1".into(),
                    tool_name: "bash".into(),
                    call_id: Some("call-7".into()),
                    reason: None,
                    signal: None,
                    arguments: None,
                },
                signal: None,
            });
            let outcome = bus
                .waterfall_scoped(&cordis_rslite::Context::new(), event, || {
                    Box::pin(async { Ok(ApprovalOutcome::Unavailable) })
                })
                .await
                .unwrap();

            assert_eq!(
                outcome,
                ApprovalOutcome::Unavailable,
                "no audit pair for call-7 exists, so the request must go unanswered"
            );
            assert!(
                bridge.session_latest_request("s1").is_none(),
                "call-7's request must not claim call-9's pending slot"
            );
            let any_timed_out = agent
                .session()
                .events()
                .iter()
                .any(|e| e.event_type == "approval/timed-out");
            assert!(
                !any_timed_out,
                "approvals wait indefinitely — no timeout event may ever be appended"
            );
        }
    }
}
