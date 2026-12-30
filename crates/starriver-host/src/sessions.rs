use crate::{
    helpers::{format_time, tool_call_arg, tool_call_label, truncate_title},
    types, HostRuntime,
};
use starriver_api_macro::api_method;
use starriver_kernel::agent::AgentRegistry;
use starriver_kernel::json::JsonValue;
use starriver_kernel::llm::{
    ContentBlock, ContextForm, Message as KernelMessage, MessageRole, MessageSource,
};
use starriver_kernel::session::{AppendOptions, SessionEvent, SessionHeader, SessionId};
use starriver_kernel::ui::UiEvent;
use std::collections::HashMap;
use std::sync::Arc;

/// The model-visible surface of a durable log as `(seq, message)` pairs,
/// derived exactly like the kernel's `derive_messages`: only events carrying
/// `SurfaceOp::Append` participate; usage-only assistant anchors (empty
/// content) and non-surface meta events (`session/title`, `session/archived`)
/// are invisible.
pub(crate) async fn load_surface_messages(
    runtime: &crate::RuntimeInner,
    session_id: &str,
) -> anyhow::Result<Vec<(u64, KernelMessage)>> {
    Ok(load_surface_entries(runtime, session_id)
        .await?
        .into_iter()
        .filter_map(|entry| entry.message.map(|message| (entry.seq, message)))
        .collect())
}

/// Per-entry instrumentation metadata (trace view): turn/step indexes,
/// chunk-derived streaming timings, and the active request route.
#[derive(Debug, Clone, Default)]
pub(crate) struct SurfaceMeta {
    pub turn: Option<u32>,
    pub step: Option<u32>,
    /// assistant/message only: first chunk time (TTFT anchor).
    pub first_chunk_ms: Option<u64>,
    /// Same (turn, step)'s step/start time (TTFT origin).
    pub step_start_ms: Option<u64>,
    pub provider: Option<String>,
    pub model: Option<String>,
    /// request/header only.
    pub header_reason: Option<String>,
    pub system: Option<String>,
}

/// One surface-log entry projected for the messages/timeline views: the
/// source event's wall-clock time, its type (`turn/end` entries carry no
/// message), and the event's own `usage` payload when present.
pub(crate) struct SurfaceEntry {
    pub seq: u64,
    pub time: u64,
    pub event_type: String,
    /// (inputTokens, outputTokens) from the event's `usage` payload —
    /// assistant messages only; `None` on legacy entries and other types.
    pub usage: Option<(u64, u64)>,
    pub message: Option<KernelMessage>,
    /// Trace instrumentation: turn/step, streaming timings, request route.
    pub meta: Option<SurfaceMeta>,
    /// Raw event payload. Only read today for `turn/end` failure reasons
    /// (`reason.kind=error` + `failure.message`): the projection surfaces the
    /// error as a system row so a failed turn stays visible in history.
    pub data: JsonValue,
}

/// Surface messages with their source event wall-clock time (ms epoch) —
/// the log already records `time`; this projects it for display timestamps.
pub(crate) async fn load_surface_entries(
    runtime: &crate::RuntimeInner,
    session_id: &str,
) -> anyhow::Result<Vec<SurfaceEntry>> {
    Ok(load_projection_parts(runtime, session_id).await?.0)
}

/// Full projection input: surface entries plus the callId→tool-name registry
/// from raw `tool/call` events (turn file-change attribution needs it — the
/// `tool/result` payload only carries the callId).
/// Model-visible message stream (`types::Message`) for a cold session — the
/// A2a-closeout replacement for the legacy `get_session_history` reads
/// (`/context-stats`, `/export`): the legacy messages table never received
/// post-migration writes, so deriving from the coordinator log is the only
/// correct source.
pub(crate) async fn load_model_messages(
    runtime: &crate::RuntimeInner,
    session_id: &str,
) -> anyhow::Result<Vec<starriver_kernel::types::Message>> {
    ensure_durable(runtime).await?;
    let inspection = runtime
        .persistence
        .coordinator()
        .load(SessionId(session_id.to_string()))
        .map_err(|error| anyhow::anyhow!("load {session_id}: {error}"))?;
    let session = starriver_kernel::session::Session::new(
        SessionId(session_id.to_string()),
        cordis_rslite::EventBus::new(),
    )
    .with_header(inspection.header.clone())
    .map_err(|error| anyhow::anyhow!("header for {session_id}: {error}"))?
    .with_seed(inspection.events.clone())
    .map_err(|error| anyhow::anyhow!("seed replay for {session_id}: {error}"))?;
    let derived = session
        .derive_messages()
        .map_err(|error| anyhow::anyhow!("derive {session_id}: {error}"))?;
    Ok(derived.into_iter().map(llm_message_to_session).collect())
}

/// Project a kernel `llm::Message` onto the legacy session `types::Message`
/// shape the host read paths (token estimates, markdown export) consume.
/// Images and custom payloads have no legacy representation and are dropped —
/// same fidelity the pre-migration store offered.
fn llm_message_to_session(msg: starriver_kernel::llm::Message) -> starriver_kernel::types::Message {
    use starriver_kernel::llm::{ContentBlock as LlmBlock, MessageRole};
    use starriver_kernel::types::{ContentBlock, Message, Role};
    let role = match msg.role {
        MessageRole::System => Role::System,
        MessageRole::User => Role::User,
        MessageRole::Assistant => Role::Assistant,
    };
    let content = msg
        .content
        .into_iter()
        .filter_map(|block| match block {
            LlmBlock::Text(text) => Some(ContentBlock::Text { text }),
            LlmBlock::Reasoning(text) => Some(ContentBlock::Thinking { text }),
            LlmBlock::ToolCall {
                id,
                name,
                arguments,
            } => Some(ContentBlock::ToolUse {
                id: id.0,
                name: name.unwrap_or_default(),
                // WI-47 Phase B: lossless conversion, no re-parse.
                input: arguments.to_serde_json().unwrap_or(serde_json::json!({})),
            }),
            LlmBlock::ToolResult {
                call_id,
                content,
                is_error,
            } => {
                let text = content
                    .into_iter()
                    .filter_map(|b| match b {
                        LlmBlock::Text(text) => Some(text),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                Some(ContentBlock::ToolResult {
                    tool_use_id: call_id.0,
                    content: text,
                    is_error,
                })
            }
            LlmBlock::Image { .. } | LlmBlock::Custom { .. } => None,
        })
        .collect();
    Message {
        role,
        content,
        meta: None,
    }
}

/// Instrumentation inputs shared by the folded projection
/// (`load_projection_parts`) and the raw archive projection
/// (`load_archive_parts`): step/start times per (turn, step), first chunk
/// time per assistant/message (via its cited chunk seqs), and the active
/// request route (request/header carries provider/model; its key includes
/// the system string so any change re-logs it).
pub(crate) struct LedgerAux {
    step_starts: HashMap<(u32, u32), u64>,
    route_by_seq: std::collections::BTreeMap<u64, (String, String)>,
    event_time: HashMap<u64, u64>,
}

impl LedgerAux {
    pub(crate) fn new(events: &[starriver_kernel::session::SessionEvent]) -> Self {
        let mut step_starts: HashMap<(u32, u32), u64> = HashMap::new();
        let mut route_by_seq: std::collections::BTreeMap<u64, (String, String)> =
            Default::default();
        let event_time: HashMap<u64, u64> = events.iter().map(|e| (e.seq, e.time)).collect();
        for event in events.iter() {
            match event.event_type.as_str() {
                "step/start" => {
                    if let (Some(t), Some(st)) = (
                        event.data.get("turn").and_then(JsonValue::as_u64),
                        event.data.get("step").and_then(JsonValue::as_u64),
                    ) {
                        step_starts
                            .entry((t as u32, st as u32))
                            .or_insert(event.time);
                    }
                }
                "assistant/message" => {
                    // First-chunk timing is derived per entry in aux_meta.
                }
                "request/header" => {
                    let config = event.data.get("config");
                    if let (Some(provider), Some(model)) = (
                        config
                            .and_then(|c| c.get("provider"))
                            .and_then(JsonValue::as_str),
                        config
                            .and_then(|c| c.get("model"))
                            .and_then(JsonValue::as_str),
                    ) {
                        route_by_seq.insert(event.seq, (provider.to_string(), model.to_string()));
                    }
                }
                _ => {}
            }
        }
        Self {
            step_starts,
            route_by_seq,
            event_time,
        }
    }

    fn meta(
        &self,
        seq: u64,
        event_type: &str,
        data: &JsonValue,
        source_seqs: &[u64],
    ) -> Option<SurfaceMeta> {
        let mut meta = SurfaceMeta::default();
        if matches!(event_type, "assistant/message" | "tool/result") {
            meta.turn = data
                .get("turn")
                .and_then(JsonValue::as_u64)
                .map(|v| v as u32);
            meta.step = data
                .get("step")
                .and_then(JsonValue::as_u64)
                .map(|v| v as u32);
        }
        if event_type == "assistant/message" {
            if let (Some(turn), Some(step)) = (meta.turn, meta.step) {
                meta.step_start_ms = self.step_starts.get(&(turn, step)).copied();
            }
            meta.first_chunk_ms = source_seqs
                .iter()
                .filter_map(|sq| self.event_time.get(sq))
                .min()
                .copied();
            let route_here = self
                .route_by_seq
                .range(..=seq)
                .next_back()
                .map(|(_, v)| v.clone());
            if let Some((provider, model)) = route_here {
                meta.provider = Some(provider.clone());
                meta.model = Some(model.clone());
            }
        }
        if event_type == "request/header" {
            meta.header_reason = Some(
                data.get("reason")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("initial")
                    .to_string(),
            );
            meta.system = data
                .get("system")
                .and_then(JsonValue::as_str)
                .map(str::to_string);
        }
        let populated = event_type == "assistant/message"
            || event_type == "request/header"
            || meta.turn.is_some();
        populated.then_some(meta)
    }
}

/// Display projection order (2026-10-26): the kernel surface fold shadows the
/// range a compaction checkpoint replaced, which is right for the model
/// window but wrong for the UI transcript — the contract is "no rendered row
/// is ever removed" (compaction affects the model window, not the Desktop
/// transcript). Re-include the seqs a **user/message** replacement shadowed
/// (that shape is only ever the compaction checkpoint; its own row is
/// Plugin-sourced and skipped by the chat projection, while the trace shows
/// it as a one-line CONTEXT marker). Replacements of any other type — the
/// tool-result prune stubs — keep shadowing their original, else the stub and
/// the original would render twice.
fn display_seq_order(
    session: &starriver_kernel::session::Session,
    by_seq: &HashMap<u64, &SessionEvent>,
) -> Vec<u64> {
    let fold = session.surface();
    let mut seqs = fold.nodes.clone();
    for replacement in &fold.replacements {
        let Some(event) = by_seq.get(&replacement.seq) else {
            continue;
        };
        if event.event_type == "user/message" {
            seqs.extend(replacement.shadowed_seqs.iter().copied());
        }
    }
    seqs.sort_unstable();
    seqs.dedup();
    seqs
}

pub(crate) async fn load_projection_parts(
    runtime: &crate::RuntimeInner,
    session_id: &str,
) -> anyhow::Result<(Vec<SurfaceEntry>, HashMap<String, String>)> {
    ensure_durable(runtime).await?;
    let inspection = runtime
        .persistence
        .coordinator()
        .load(SessionId(session_id.to_string()))
        .map_err(|error| anyhow::anyhow!("load {session_id}: {error}"))?;
    // Rebuild an ephemeral session over the balanced log so the kernel's own
    // surface fold applies (the seed is contiguous by construction).
    let session = starriver_kernel::session::Session::new(
        SessionId(session_id.to_string()),
        cordis_rslite::EventBus::new(),
    )
    .with_header(inspection.header.clone())
    .map_err(|error| anyhow::anyhow!("header for {session_id}: {error}"))?
    .with_seed(inspection.events.clone())
    .map_err(|error| anyhow::anyhow!("seed replay for {session_id}: {error}"))?;
    let by_seq: HashMap<u64, &SessionEvent> = inspection
        .events
        .iter()
        .map(|event| (event.seq, event))
        .collect();
    let mut pairs = Vec::new();
    let mut tool_names: HashMap<String, String> = HashMap::new();
    for event in inspection.events.iter() {
        if event.event_type == "tool/call" {
            if let (Some(call_id), Some(name)) = (
                event.data.get("callId").and_then(JsonValue::as_str),
                event.data.get("name").and_then(JsonValue::as_str),
            ) {
                tool_names.insert(call_id.to_string(), name.to_string());
            }
        }
    }
    let aux = LedgerAux::new(&inspection.events);
    for seq in display_seq_order(&session, &by_seq) {
        let Some(event) = by_seq.get(&seq) else {
            continue;
        };
        // Turn token totals ride the event's own `usage` payload (assistant
        // messages; Null on legacy entries written before the adapters fed
        // usage through).
        let usage = event.data.get("usage").and_then(|u| {
            Some((
                u.get("inputTokens").and_then(JsonValue::as_u64)?,
                u.get("outputTokens").and_then(JsonValue::as_u64)?,
            ))
        });
        // Decode the message body; `None` = the entry matters without one
        // (usage anchors, turn/end markers).
        let decoded: Option<KernelMessage> = match event.event_type.as_str() {
            "user/message" => match KernelMessage::from_json(event.data.clone()) {
                Ok(message) => Some(message),
                Err(error) => {
                    tracing::warn!(session = %session_id, seq, %error, "undecodable log entry skipped");
                    continue;
                }
            },
            "assistant/message" | "tool/result" => {
                let inner = event
                    .data
                    .get("message")
                    .cloned()
                    .unwrap_or(JsonValue::Null);
                match KernelMessage::from_json(inner) {
                    // Usage anchors carry no renderable content — the entry
                    // survives for its usage, the message is dropped.
                    Ok(message) if message.content.is_empty() => None,
                    Ok(message) => Some(message),
                    Err(error) => {
                        tracing::warn!(session = %session_id, seq, %error, "undecodable log entry skipped");
                        continue;
                    }
                }
            }
            "turn/end" => None,
            _ => continue,
        };
        pairs.push(SurfaceEntry {
            seq,
            time: event.time,
            event_type: event.event_type.clone(),
            usage,
            message: decoded.clone(),
            data: event.data.clone(),
            meta: aux.meta(
                seq,
                &event.event_type,
                &event.data,
                &event.source_event_seqs,
            ),
        });
    }
    // `turn/end` carries no surface op, so it never becomes a surface node —
    // merge those entries in from the raw log (by seq) so the turn projection
    // can close each turn's duration/tokens window. `request/header` is the
    // same (log-only) and matters for the trace: it carries the FULL
    // assembled system prompt actually sent to the LLM.
    let turn_ends = inspection
        .events
        .iter()
        .filter(|event| event.event_type == "turn/end")
        .map(|event| SurfaceEntry {
            seq: event.seq,
            time: event.time,
            event_type: "turn/end".into(),
            usage: None,
            message: None,
            meta: None,
            data: event.data.clone(),
        })
        .collect::<Vec<_>>();
    let headers = inspection
        .events
        .iter()
        .filter(|event| event.event_type == "request/header")
        .filter_map(|event| {
            let system = event.data.get("system").and_then(JsonValue::as_str)?;
            let reason = event
                .data
                .get("reason")
                .and_then(JsonValue::as_str)
                .unwrap_or("initial")
                .to_string();
            Some(SurfaceEntry {
                seq: event.seq,
                time: event.time,
                event_type: "request/header".into(),
                usage: None,
                message: None,
                data: JsonValue::Null,
                meta: Some(SurfaceMeta {
                    header_reason: Some(reason),
                    system: Some(system.to_string()),
                    ..Default::default()
                }),
            })
        })
        .collect::<Vec<_>>();
    let mut aux = turn_ends;
    aux.extend(headers);
    // Context compaction checkpoints: log-only events (no surface op) that
    // used to be dropped here — the live stream shows the fold row via
    // UiEvent::Compaction, but a reload rebuilt the transcript WITHOUT it and
    // the checkpoint vanished from the Desktop UI (2026-10-26). Merge them in
    // at their seq position; the projections decide how to render them.
    aux.extend(
        inspection
            .events
            .iter()
            .filter(|event| event.event_type == "compaction/summary")
            .map(|event| SurfaceEntry {
                seq: event.seq,
                time: event.time,
                event_type: "compaction/summary".into(),
                usage: None,
                message: None,
                data: event.data.clone(),
                meta: None,
            }),
    );
    if aux.is_empty() {
        return Ok((pairs, tool_names));
    }
    aux.sort_by_key(|e| e.seq);
    let mut merged = Vec::with_capacity(pairs.len() + aux.len());
    let mut base = pairs.into_iter().peekable();
    let mut ends = aux.into_iter().peekable();
    loop {
        match (base.peek(), ends.peek()) {
            (Some(b), Some(e)) => {
                if b.seq <= e.seq {
                    merged.push(base.next().unwrap());
                } else {
                    merged.push(ends.next().unwrap());
                }
            }
            (Some(_), None) => merged.push(base.next().unwrap()),
            (None, Some(_)) => merged.push(ends.next().unwrap()),
            (None, None) => break,
        }
    }
    Ok((merged, tool_names))
}

/// D4: the last `turn/end` reason for a session — `(kind, failure_message)`.
/// `turn/end` is log-only (never a surface node), so this reads the raw log
/// directly rather than the projected surface. `None` when the session is
/// unknown or has no `turn/end` yet. The reason payload is nested under
/// `reason` (`{turn, reason:{kind, failure?}}`).
pub(crate) async fn load_last_turn_end_reason(
    runtime: &crate::RuntimeInner,
    session_id: &str,
) -> Option<(String, Option<String>)> {
    let inspection = runtime
        .persistence
        .coordinator()
        .load(SessionId(session_id.to_string()))
        .ok()?;
    let last = inspection
        .events
        .iter()
        .filter(|event| event.event_type == "turn/end")
        .max_by_key(|event| event.seq)?;
    let reason = last.data.get("reason")?;
    let kind = reason.as_str_at("kind")?.to_string();
    let failure_message = reason
        .get("failure")
        .and_then(|failure| failure.as_str_at("message"))
        .map(str::to_string);
    Some((kind, failure_message))
}

/// Full-history archive projection (`session.archive`): identical decode to
/// `load_projection_parts`, but driven directly by the persisted ledger in
/// seq order — the kernel surface fold (compaction/summary shadowing) is
/// NEVER applied, so entries shadowed by a context compaction still project.
/// Compaction checkpoints come back as their own SurfaceEntry rows
/// (`compaction/summary`, message None) for `project_archive_trace` to label.
/// Returns `(entries, compaction_count, tool_names)`.
pub(crate) async fn load_archive_parts(
    runtime: &crate::RuntimeInner,
    session_id: &str,
) -> anyhow::Result<(Vec<SurfaceEntry>, u32, HashMap<String, String>)> {
    ensure_durable(runtime).await?;
    let inspection = runtime
        .persistence
        .coordinator()
        .load(SessionId(session_id.to_string()))
        .map_err(|error| anyhow::anyhow!("load {session_id}: {error}"))?;
    let aux = LedgerAux::new(&inspection.events);
    let mut tool_names: HashMap<String, String> = HashMap::new();
    for event in inspection.events.iter() {
        if event.event_type == "tool/call" {
            if let (Some(call_id), Some(name)) = (
                event.data.get("callId").and_then(JsonValue::as_str),
                event.data.get("name").and_then(JsonValue::as_str),
            ) {
                tool_names.insert(call_id.to_string(), name.to_string());
            }
        }
    }
    let mut out: Vec<SurfaceEntry> = Vec::new();
    let mut compactions: u32 = 0;
    for event in inspection.events.iter() {
        let seq = event.seq;
        match event.event_type.as_str() {
            "user/message" => match KernelMessage::from_json(event.data.clone()) {
                Ok(message) => out.push(SurfaceEntry {
                    seq,
                    time: event.time,
                    event_type: event.event_type.clone(),
                    usage: None,
                    message: Some(message),
                    data: event.data.clone(),
                    meta: None,
                }),
                Err(error) => {
                    tracing::warn!(session = %session_id, seq, %error, "archive: undecodable user entry skipped");
                }
            },
            "assistant/message" | "tool/result" => {
                let usage = event.data.get("usage").and_then(|u| {
                    Some((
                        u.get("inputTokens").and_then(JsonValue::as_u64)?,
                        u.get("outputTokens").and_then(JsonValue::as_u64)?,
                    ))
                });
                let inner = event
                    .data
                    .get("message")
                    .cloned()
                    .unwrap_or(JsonValue::Null);
                let decoded: Option<KernelMessage> = match KernelMessage::from_json(inner) {
                    Ok(message) if message.content.is_empty() => None,
                    Ok(message) => Some(message),
                    Err(error) => {
                        tracing::warn!(session = %session_id, seq, %error, "archive: undecodable log entry skipped");
                        continue;
                    }
                };
                out.push(SurfaceEntry {
                    seq,
                    time: event.time,
                    event_type: event.event_type.clone(),
                    usage,
                    message: decoded,
                    data: event.data.clone(),
                    meta: aux.meta(
                        seq,
                        &event.event_type,
                        &event.data,
                        &event.source_event_seqs,
                    ),
                });
            }
            "turn/end" => out.push(SurfaceEntry {
                seq,
                time: event.time,
                event_type: "turn/end".into(),
                usage: None,
                message: None,
                data: event.data.clone(),
                meta: None,
            }),
            "request/header" => {
                let system = event.data.get("system").and_then(JsonValue::as_str);
                let reason = event
                    .data
                    .get("reason")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("initial");
                out.push(SurfaceEntry {
                    seq,
                    time: event.time,
                    event_type: "request/header".into(),
                    usage: None,
                    message: None,
                    data: JsonValue::Null,
                    meta: Some(SurfaceMeta {
                        header_reason: Some(reason.to_string()),
                        system: system.map(str::to_string),
                        ..Default::default()
                    }),
                });
            }
            "compaction/summary" => {
                compactions += 1;
                out.push(SurfaceEntry {
                    seq,
                    time: event.time,
                    event_type: "compaction/summary".into(),
                    usage: None,
                    message: None,
                    data: event.data.clone(),
                    meta: None,
                });
            }
            _ => {}
        }
    }
    Ok((out, compactions, tool_names))
}

/// Trace projection for the archive: the folded projection plus labeled
/// CONTEXT rows for every compaction checkpoint, merged in seq order.
pub(crate) fn project_archive_trace(
    entries: Vec<SurfaceEntry>,
    tool_names: &HashMap<String, String>,
) -> (Vec<types::SessionTraceEntry>, u32) {
    let mut compactions: u32 = 0;
    let mut marks: Vec<types::SessionTraceEntry> = Vec::new();
    for entry in &entries {
        if entry.event_type != "compaction/summary" {
            continue;
        }
        compactions += 1;
        let summary = entry
            .data
            .get("summary")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string();
        let shadowed = |key: &str| entry.data.get(key).and_then(JsonValue::as_u64);
        let mut text = String::from("[context compaction]\n\n");
        if summary.trim().is_empty() {
            text.push_str("(no summary text recorded)");
        } else {
            text.push_str(&summary);
        }
        if let (Some(start), Some(end)) = (shadowed("shadowedStart"), shadowed("shadowedEnd")) {
            text.push_str(&format!("\n\n(entries {start}–{end} folded out of the live context; they remain in the ledger and are shown around this row.)"));
        }
        marks.push(types::SessionTraceEntry {
            kind: "compaction".to_string(),
            text,
            tool_name: None,
            tool_input: None,
            tool_output: None,
            tool_ok: None,
            seq: entry.seq as f64,
            time_ms: entry.time as f64,
            turn: None,
            step: None,
            input_tokens: None,
            output_tokens: None,
            provider: None,
            model: None,
            duration_ms: None,
            ttft_ms: None,
            meta: None,
        });
    }
    let mut rows = project_trace_entries(entries, tool_names);
    if !marks.is_empty() {
        rows.extend(marks);
        rows.sort_by(|a, b| {
            a.seq
                .partial_cmp(&b.seq)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    (rows, compactions)
}

/// Chat-view archive projection (`session.archiveMessages`): the folded
/// projection plus a `compaction`-role row per checkpoint — the same shape
/// the live stream emits (UiEvent::Compaction → role "compaction"), so the
/// UI renders archive markers identically to live ones.
pub(crate) fn project_archive_chat_messages(
    entries: Vec<SurfaceEntry>,
    tool_names: &HashMap<String, String>,
) -> Vec<types::ChatMessage> {
    let mut marks: Vec<(u64, u64, String)> = Vec::new();
    for entry in &entries {
        if entry.event_type != "compaction/summary" {
            continue;
        }
        let summary = entry
            .data
            .get("summary")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string();
        marks.push((entry.seq, entry.time, summary));
    }
    let mut rows = project_chat_messages(entries, tool_names);
    for (seq, time, summary) in marks {
        let pos = rows
            .iter()
            .position(|r| matches!(r.seq, Some(rs) if rs > seq))
            .unwrap_or(rows.len());
        rows.insert(
            pos,
            types::ChatMessage {
                role: "compaction".to_string(),
                content: summary,
                seq: Some(seq),
                ts: Some(time),
                usage: None,
                duration_ms: None,
                done_ts: None,
                file_changes: None,
            },
        );
    }
    rows
}

fn role_str(role: &MessageRole) -> &'static str {
    match role {
        MessageRole::System => "system",
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
    }
}

/// Flatten rendered content blocks to plain lines, mirroring the legacy
/// presentation: raw text, labeled tool calls, check/cross-headed results.
pub(crate) fn flatten_blocks(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.clone()),
            ContentBlock::Reasoning(_) => None,
            ContentBlock::Image { .. } => None,
            ContentBlock::ToolCall {
                id: _,
                name,
                arguments,
            } => {
                let name = name.clone().unwrap_or_default();
                // WI-47 Phase B: lossless conversion (a String argument —
                // malformed ingress — shows verbatim via tool_call_arg).
                let parsed: Option<serde_json::Value> = arguments.to_serde_json().ok();
                let arg = tool_call_arg(parsed.as_ref());
                Some(tool_call_label(&name, &arg))
            }
            ContentBlock::ToolResult {
                call_id: _,
                content,
                is_error,
            } => {
                let head = if *is_error { "✗ " } else { "✓ " };
                let inner: String = flatten_blocks(content);
                Some(format!("{head}{inner}"))
            }
            ContentBlock::Custom { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Split one surface message into display pieces for `get_session_messages`:
/// prose keeps its own role, while tool calls/results become separate `tool`
/// rows — the shape the frontend's stored-row renderer expects (tool cards with
/// ✓/✗-prefixed result bodies). `flatten_blocks` alone would inline a file-sized
/// tool output into the assistant prose, where markdown collapses every newline.
/// The backtrack timeline keeps using `flatten_blocks` (seq-per-node must stay
/// 1:1 for fork cutoffs); this split is display-only.
/// Append pieces and stamp the source entry's seq onto each (BUG-86).
fn stamp_seq(out: &mut Vec<types::ChatMessage>, pieces: Vec<types::ChatMessage>, seq: u64) {
    for mut piece in pieces {
        piece.seq = Some(seq);
        out.push(piece);
    }
}

pub(crate) fn display_pieces(
    role: &str,
    blocks: &[ContentBlock],
    ts: u64,
) -> Vec<types::ChatMessage> {
    let mut out: Vec<types::ChatMessage> = Vec::new();
    // Multimodal user input (text + attached images) must stay ONE display row:
    // both frontend views derive turns from user rows, so a split row would
    // open a phantom turn per attachment (2026-11-13: the trajectory showed
    // 8 turns for 6 real ones). Tool blocks inside a user message (the
    // kernel's tool-result feedback) keep their own rows — they are role
    // "tool" and never anchor a turn.
    if role == "user" {
        let mut merged = String::new();
        for block in blocks {
            let piece = match block {
                ContentBlock::Text(text) => text.clone(),
                ContentBlock::Image { attachment } => {
                    let Some(file_id) = attachment.as_str_at("fileId") else {
                        continue;
                    };
                    let media = attachment.as_str_at("mediaType").unwrap_or("image");
                    format!("![图片 {media}]({file_id})")
                }
                _ => continue,
            };
            if !merged.is_empty() {
                merged.push('\n');
            }
            merged.push_str(&piece);
        }
        if !merged.is_empty() {
            out.push(types::ChatMessage {
                role: role.to_string(),
                content: merged,
                ts: Some(ts),
                usage: None,
                duration_ms: None,
                done_ts: None,
                file_changes: None,
                seq: None,
            });
        }
        for block in blocks {
            match block {
                ContentBlock::ToolCall {
                    name, arguments, ..
                } => {
                    let parsed: Option<serde_json::Value> = arguments.to_serde_json().ok();
                    let arg = tool_call_arg(parsed.as_ref());
                    out.push(types::ChatMessage {
                        role: "tool".to_string(),
                        content: tool_call_label(&name.clone().unwrap_or_default(), &arg),
                        ts: Some(ts),
                        usage: None,
                        duration_ms: None,
                        done_ts: None,
                        file_changes: None,
                        seq: None,
                    });
                }
                ContentBlock::ToolResult {
                    content, is_error, ..
                } => {
                    let head = if *is_error { "✗" } else { "✓" };
                    out.push(types::ChatMessage {
                        role: "tool".to_string(),
                        content: format!("{head}\n{}", flatten_blocks(content)),
                        ts: Some(ts),
                        usage: None,
                        duration_ms: None,
                        done_ts: None,
                        file_changes: None,
                        seq: None,
                    });
                }
                _ => {}
            }
        }
        return out;
    }
    for block in blocks {
        match block {
            ContentBlock::Text(text) => out.push(types::ChatMessage {
                role: role.to_string(),
                content: text.clone(),
                ts: Some(ts),
                usage: None,
                duration_ms: None,
                done_ts: None,
                file_changes: None,
                seq: None,
            }),
            // WI-1 P1: reference blocks render back as markdown image lines
            // so history keeps showing the image (pre-P0 logs carried the
            // same shape inline in the text). The desktop renderer resolves
            // `sha256:` refs to thumbnails via `attachments.read`; blocks
            // without a fileId (legacy inline) stay dropped — their text
            // already carried the visible ref.
            ContentBlock::Image { attachment } => {
                let Some(file_id) = attachment.as_str_at("fileId") else {
                    continue;
                };
                let media = attachment.as_str_at("mediaType").unwrap_or("image");
                out.push(types::ChatMessage {
                    role: role.to_string(),
                    content: format!("![图片 {media}]({file_id})"),
                    ts: Some(ts),
                    usage: None,
                    duration_ms: None,
                    done_ts: None,
                    file_changes: None,
                    seq: None,
                });
            }
            ContentBlock::ToolCall {
                name, arguments, ..
            } => {
                let name = name.clone().unwrap_or_default();
                // WI-47 Phase B: lossless conversion (a String argument —
                // malformed ingress — shows verbatim via tool_call_arg).
                let parsed: Option<serde_json::Value> = arguments.to_serde_json().ok();
                let arg = tool_call_arg(parsed.as_ref());
                out.push(types::ChatMessage {
                    role: "tool".to_string(),
                    content: tool_call_label(&name, &arg),
                    ts: Some(ts),
                    usage: None,
                    duration_ms: None,
                    done_ts: None,
                    file_changes: None,
                    seq: None,
                });
            }
            ContentBlock::ToolResult {
                content, is_error, ..
            } => {
                let head = if *is_error { "✗" } else { "✓" };
                out.push(types::ChatMessage {
                    role: "tool".to_string(),
                    content: format!("{head}\n{}", flatten_blocks(content)),
                    ts: Some(ts),
                    usage: None,
                    duration_ms: None,
                    done_ts: None,
                    file_changes: None,
                    seq: None,
                });
            }
            // Chain-of-thought blocks ride inside the assistant message and are
            // already persisted in the log — project them as `thinking` rows so
            // the UI can replay them in place (collapsed by default).
            ContentBlock::Reasoning(text) => {
                out.push(types::ChatMessage {
                    role: "thinking".to_string(),
                    content: text.clone(),
                    ts: Some(ts),
                    usage: None,
                    duration_ms: None,
                    done_ts: None,
                    file_changes: None,
                    seq: None,
                });
            }
            _ => {}
        }
    }
    out
}

/// Project surface entries into display messages. Each turn's per-message
/// usage is folded onto its final assistant text piece, and the turn
/// duration is derived from the first-event→turn/end wall-clock window
/// (Option 2: pure projection — the log already carries every timestamp).
/// `turn/end` also supplies the accurate doneTs for that piece, plus the
/// turn's file-change summary parsed from edit/write/patch tool results
/// (latest diff per path; `tool_names` attributes results to their tool).
pub(crate) fn project_chat_messages(
    entries: Vec<SurfaceEntry>,
    tool_names: &HashMap<String, String>,
) -> Vec<types::ChatMessage> {
    let mut out: Vec<types::ChatMessage> = Vec::new();
    let mut turn_first_time: Option<u64> = None;
    let mut turn_tokens: (u64, u64) = (0, 0);
    let mut last_text: Option<usize> = None;
    let mut turn_files: HashMap<String, types::FileChange> = HashMap::new();

    for entry in entries {
        match entry.event_type.as_str() {
            "user/message" => {
                // Plugin-injected model-visible plumbing messages (runtime-context
                // snapshots, time-context samples) are not user input: keep them
                // out of the history timeline and away from the turn-start anchor.
                if let Some(message) = &entry.message {
                    if matches!(message.source, MessageSource::Plugin { .. }) {
                        continue;
                    }
                }
                // A mid-turn user message exists too (the kernel feeds tool
                // results back as user-role input), so this is NOT a turn
                // boundary — only `turn/end` settles the accumulation. The
                // start time is anchored at the first user message only.
                if turn_first_time.is_none() {
                    turn_first_time = Some(entry.time);
                }
                if let Some(message) = entry.message {
                    let role = role_str(&message.role);
                    stamp_seq(
                        &mut out,
                        display_pieces(&role, &message.content, entry.time),
                        entry.seq,
                    );
                }
            }
            "assistant/message" => {
                if let Some((input, output)) = entry.usage {
                    turn_tokens.0 += input;
                    turn_tokens.1 += output;
                }
                if let Some(message) = entry.message {
                    let role = role_str(&message.role);
                    let pieces = display_pieces(&role, &message.content, entry.time);
                    for mut piece in pieces {
                        piece.seq = Some(entry.seq);
                        if piece.role == "assistant" && !piece.content.is_empty() {
                            last_text = Some(out.len());
                        }
                        out.push(piece);
                    }
                }
            }
            "tool/result" => {
                if let Some(message) = &entry.message {
                    let role = role_str(&message.role);
                    stamp_seq(
                        &mut out,
                        display_pieces(&role, &message.content, entry.time),
                        entry.seq,
                    );
                    for block in &message.content {
                        let ContentBlock::ToolResult {
                            call_id,
                            content,
                            is_error,
                        } = block
                        else {
                            continue;
                        };
                        if *is_error {
                            continue;
                        }
                        let Some(name) = tool_names.get(&call_id.0) else {
                            continue;
                        };
                        if name != "edit" && name != "write" && name != "patch" {
                            continue;
                        }
                        let text = flatten_blocks(content);
                        for change in parse_file_changes(&text) {
                            turn_files.insert(change.path.clone(), change);
                        }
                    }
                }
            }
            "turn/end" => {
                // The turn's final assistant text piece carries the totals.
                if let Some(idx) = last_text {
                    let piece = &mut out[idx];
                    if let Some(start) = turn_first_time {
                        piece.duration_ms = Some(entry.time.saturating_sub(start));
                    }
                    piece.done_ts = Some(entry.time);
                    if turn_tokens != (0, 0) {
                        piece.usage = Some(types::TokenTotals {
                            input_tokens: turn_tokens.0,
                            output_tokens: turn_tokens.1,
                        });
                    }
                    if !turn_files.is_empty() {
                        let mut files: Vec<types::FileChange> =
                            turn_files.values().cloned().collect();
                        files.sort_by(|a, b| a.path.cmp(&b.path));
                        piece.file_changes = Some(files);
                    }
                }
                turn_first_time = None;
                turn_tokens = (0, 0);
                last_text = None;
                turn_files.clear();
                // A failed turn carries its reason in the raw payload
                // (`reason.kind=error` + `failure.message`). Surface it as a
                // system row so the failure (e.g. insufficient balance)
                // stays visible after a reload — without this the failed turn
                // vanishes from history and consecutive failed prompts look
                // like one merged message.
                let failure = entry
                    .data
                    .get("reason")
                    .filter(|r| r.get("kind").and_then(JsonValue::as_str) == Some("error"))
                    .and_then(|r| r.get("failure"))
                    .and_then(|f| f.get("message"))
                    .and_then(JsonValue::as_str)
                    .filter(|m| !m.trim().is_empty());
                if let Some(message) = failure {
                    stamp_seq(
                        &mut out,
                        vec![types::ChatMessage {
                            role: "system".to_string(),
                            content: format!("❌ {message}"),
                            ts: Some(entry.time),
                            usage: None,
                            duration_ms: None,
                            done_ts: None,
                            file_changes: None,
                            seq: Some(entry.seq),
                        }],
                        entry.seq,
                    );
                }
            }
            "compaction/summary" => {
                // Context compaction checkpoint: re-emit the fold row on
                // history reload (parity with the live UiEvent::Compaction
                // path) — the renderer renders role "compaction" as a
                // CompactionRow disclosure. Empty-summary checkpoints
                // (start/end bookkeeping) stay silent.
                let summary = entry
                    .data
                    .get("summary")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default();
                if !summary.trim().is_empty() {
                    stamp_seq(
                        &mut out,
                        vec![types::ChatMessage {
                            role: "compaction".to_string(),
                            content: summary.to_string(),
                            ts: Some(entry.time),
                            usage: None,
                            duration_ms: None,
                            done_ts: None,
                            file_changes: None,
                            seq: None,
                        }],
                        entry.seq,
                    );
                }
            }
            _ => {
                if let Some(message) = entry.message {
                    let role = role_str(&message.role);
                    stamp_seq(
                        &mut out,
                        display_pieces(&role, &message.content, entry.time),
                        entry.seq,
                    );
                }
            }
        }
    }
    out
}

/// Project surface entries into TrajectoryView trace entries: every content
/// Byte-for-byte live consistency (open-turn snapshot stream): the open-turn
/// slice. Cut from the last `user/message` (inclusive) to the end — the turn
/// header / tool / assistant content after it all fall inside the range, and
/// the full projection agrees entry-by-entry with the slice projection over
/// that range. Returns `(turn_index, slice)`; turn_index is the count of
/// user/message entries before the slice (0-based turn ordinal). No user
/// entry (the turn has not started) → None.
pub(crate) fn open_turn_slice(mut entries: Vec<SurfaceEntry>) -> Option<(u32, Vec<SurfaceEntry>)> {
    let last_user = entries
        .iter()
        .rposition(|e| e.event_type == "user/message")?;
    let turn_index = entries[..=last_user]
        .iter()
        .filter(|e| e.event_type == "user/message")
        .count() as u32
        - 1;
    let slice = entries.split_off(last_user);
    Some((turn_index, slice))
}

/// Build a TraceSnapshot event from the slice (same-source projection via
/// `project_trace_entries`; identical-content skipping is hashed by the caller).
pub(crate) fn build_trace_snapshot(
    session_id: &str,
    epoch: u64,
    turn_index: u32,
    slice: Vec<SurfaceEntry>,
    tool_names: &HashMap<String, String>,
) -> Option<starriver_kernel::ui::UiEvent> {
    let projected = project_trace_entries(slice, tool_names);
    let entries = serde_json::to_value(&projected).ok()?;
    Some(UiEvent::TraceSnapshot {
        version: UiEvent::VERSION,
        session_id: session_id.to_string(),
        epoch,
        turn_index,
        open: true,
        via_remote: false,
        entries,
    })
}

/// block kind becomes its own chronological row (user/assistant text, thinking
/// for reasoning blocks, tool_use with name+input, tool_result with output+ok).
/// Plugin-sourced plumbing messages (runtime-context snapshots) are excluded,
/// matching project_chat_messages.
/// WI-265: presentation meta is persisted verbatim on the `tool/result` event
/// data (agent-loop `append_tool_result`); surface it on tool_result trace rows
/// so replay renders `meta.ui` widgets exactly like the live path. Only
/// tool/result events carry it; absent/malformed meta → None, keeping old
/// sessions' JSON shape byte-identical (skip_serializing_if).
fn tool_result_meta(entry: &SurfaceEntry) -> Option<serde_json::Value> {
    if entry.event_type != "tool/result" {
        return None;
    }
    entry.data.get("meta").and_then(|v| v.to_serde_json().ok())
}

pub(crate) fn project_trace_entries(
    entries: Vec<SurfaceEntry>,
    tool_names: &HashMap<String, String>,
) -> Vec<types::SessionTraceEntry> {
    let mut out = Vec::new();
    let empty_row = || types::SessionTraceEntry {
        kind: String::new(),
        text: String::new(),
        tool_name: None,
        tool_input: None,
        tool_output: None,
        tool_ok: None,
        seq: 0.0,
        time_ms: 0.0,
        turn: None,
        step: None,
        input_tokens: None,
        output_tokens: None,
        provider: None,
        model: None,
        duration_ms: None,
        ttft_ms: None,
        meta: None,
    };
    for entry in entries {
        if entry.event_type == "request/header" {
            let entry_meta = entry.meta.clone();
            let meta = entry_meta.as_ref();
            let reason = meta
                .and_then(|m| m.header_reason.as_deref())
                .unwrap_or("initial");
            let system = meta.and_then(|m| m.system.as_deref()).unwrap_or("");
            let label = if reason == "change" {
                "system prompt (changed)"
            } else {
                "system prompt"
            };
            out.push(types::SessionTraceEntry {
                kind: "system".to_string(),
                text: format!("[{label}]\n\n{system}"),
                tool_name: None,
                tool_input: None,
                tool_output: None,
                tool_ok: None,
                seq: entry.seq as f64,
                time_ms: entry.time as f64,
                turn: None,
                step: None,
                input_tokens: None,
                output_tokens: None,
                provider: None,
                model: None,
                duration_ms: None,
                ttft_ms: None,
                meta: None,
            });
            continue;
        }
        if entry.event_type == "compaction/summary" {
            // Context compaction checkpoint: a CONTEXT row so the ledger shows
            // where the model window was folded (chat re-renders the same
            // checkpoint as its CompactionRow fold).
            let summary = entry
                .data
                .get("summary")
                .and_then(JsonValue::as_str)
                .unwrap_or_default();
            if !summary.trim().is_empty() {
                out.push(types::SessionTraceEntry {
                    kind: "context".to_string(),
                    text: format!("[context compaction]\n\n{summary}"),
                    tool_name: None,
                    tool_input: None,
                    tool_output: None,
                    tool_ok: None,
                    seq: entry.seq as f64,
                    time_ms: entry.time as f64,
                    turn: None,
                    step: None,
                    input_tokens: None,
                    output_tokens: None,
                    provider: None,
                    model: None,
                    duration_ms: None,
                    ttft_ms: None,
                    meta: None,
                });
            }
            continue;
        }
        let entry_seq = entry.seq;
        let entry_time = entry.time;
        let entry_meta = entry.meta.clone();
        let entry_usage = entry.usage;
        let result_meta = tool_result_meta(&entry);
        let Some(message) = entry.message else {
            continue;
        };
        // Plugin-sourced snapshot injections (runtime-context, agent
        // instructions, time-context) are model-visible context, not user
        // input — the trajectory shows them as CONTEXT rows (the chat view
        // keeps hiding them).
        let base_fields = |out: &mut types::SessionTraceEntry| {
            out.seq = entry_seq as f64;
            out.time_ms = entry_time as f64;
            if let Some(meta) = &entry_meta {
                out.turn = meta.turn.map(|v| v as f64);
                out.step = meta.step.map(|v| v as f64);
                out.provider = meta.provider.clone();
                out.model = meta.model.clone();
                if let Some(first) = meta.first_chunk_ms {
                    out.ttft_ms =
                        Some(first.saturating_sub(meta.step_start_ms.unwrap_or(first)) as f64);
                    out.duration_ms = Some(entry_time.saturating_sub(first) as f64);
                }
            }
        };
        if let MessageSource::Plugin { plugin, form } = &message.source {
            let text = match form {
                Some(ContextForm::Snapshot { sections, .. }) => {
                    let mut text = format!("[{plugin}]");
                    for section in sections {
                        text.push_str(&format!("\n\n## {}\n{}", section.name, section.text));
                    }
                    text
                }
                Some(ContextForm::Notice { summary }) => format!("[{plugin}] {summary}"),
                _ => format!("[{plugin}]"),
            };
            let mut row = types::SessionTraceEntry {
                kind: "context".to_string(),
                text,
                tool_name: Some(plugin.clone()),
                tool_input: None,
                tool_output: None,
                tool_ok: None,
                seq: 0.0,
                time_ms: 0.0,
                turn: None,
                step: None,
                input_tokens: None,
                output_tokens: None,
                provider: None,
                model: None,
                duration_ms: None,
                ttft_ms: None,
                meta: None,
            };
            base_fields(&mut row);
            out.push(row);
            continue;
        }
        let role = role_str(&message.role);
        // Multimodal user input stays ONE user row (see display_pieces): each
        // user row anchors a trajectory turn, so a split row would open a
        // phantom turn per attachment. Tool blocks keep their own rows.
        if role == "user" {
            let mut merged = String::new();
            for block in &message.content {
                let piece = match block {
                    ContentBlock::Text(text) => text.clone(),
                    ContentBlock::Image { attachment } => {
                        let text = if let Some(file_id) = attachment.as_str_at("fileId") {
                            let media = attachment.as_str_at("mediaType").unwrap_or("image");
                            format!("![图片 {media}]({file_id})")
                        } else if let Some(url) = attachment.as_str_at("url") {
                            format!("![image]({url})")
                        } else {
                            continue;
                        };
                        text
                    }
                    _ => continue,
                };
                if !merged.is_empty() {
                    merged.push('\n');
                }
                merged.push_str(&piece);
            }
            if !merged.is_empty() {
                let mut row = empty_row();
                row.kind = "user".to_string();
                row.text = merged;
                base_fields(&mut row);
                out.push(row);
            }
            for block in &message.content {
                if let ContentBlock::ToolResult {
                    content, is_error, ..
                } = block
                {
                    let mut row = empty_row();
                    row.kind = "tool_result".to_string();
                    row.tool_output = Some(flatten_blocks(content));
                    row.tool_ok = Some(!*is_error);
                    row.meta = result_meta.clone();
                    base_fields(&mut row);
                    out.push(row);
                }
            }
            continue;
        }
        for block in &message.content {
            match block {
                ContentBlock::Text(text) => {
                    let kind = if role == "user" { "user" } else { "assistant" };
                    let mut row = empty_row();
                    row.kind = kind.to_string();
                    row.text = text.clone();
                    base_fields(&mut row);
                    if role == "assistant" {
                        if let Some((input, output)) = entry_usage {
                            row.input_tokens = Some(input as f64);
                            row.output_tokens = Some(output as f64);
                        }
                    }
                    out.push(row);
                }
                ContentBlock::Reasoning(text) => {
                    let mut row = empty_row();
                    row.kind = "thinking".to_string();
                    row.text = text.clone();
                    base_fields(&mut row);
                    out.push(row);
                }
                ContentBlock::ToolCall {
                    id,
                    name,
                    arguments,
                } => {
                    let name = name
                        .clone()
                        .or_else(|| tool_names.get(&id.0).cloned())
                        .unwrap_or_default();
                    let mut row = empty_row();
                    row.kind = "tool_use".to_string();
                    row.tool_name = Some(name);
                    row.tool_input = arguments.to_json_string().ok();
                    base_fields(&mut row);
                    out.push(row);
                }
                ContentBlock::ToolResult {
                    content, is_error, ..
                } => {
                    let mut row = empty_row();
                    row.kind = "tool_result".to_string();
                    row.tool_output = Some(flatten_blocks(content));
                    row.tool_ok = Some(!*is_error);
                    row.meta = result_meta.clone();
                    base_fields(&mut row);
                    out.push(row);
                }
                ContentBlock::Image { attachment } => {
                    // WI-182 (mobile): reference blocks render as markdown
                    // image lines so history keeps the image on the desktop
                    // AND the phone (sha256: refs resolve via attachments.read).
                    // Blocks with neither a fileId nor a url stay dropped.
                    let kind = if role == "user" { "user" } else { "assistant" };
                    let mut row = empty_row();
                    if let Some(file_id) = attachment.as_str_at("fileId") {
                        let media = attachment.as_str_at("mediaType").unwrap_or("image");
                        row.text = format!("![图片 {media}]({file_id})");
                    } else if let Some(url) = attachment.as_str_at("url") {
                        row.text = format!("![image]({url})");
                    } else {
                        continue;
                    }
                    row.kind = kind.to_string();
                    base_fields(&mut row);
                    out.push(row);
                }
                _ => {}
            }
        }
    }
    // The initial system prompt belongs to the session preamble (pins
    // "Initial System Prompt" to the top), but the ledger logs it at
    // first-request time — AFTER turn 1's user message. Hoist the first
    // `reason: "initial"` header row to the front; later "(changed)" headers
    // keep their chronological position.
    if let Some(pos) = out
        .iter()
        .position(|e| e.kind == "system" && e.text.starts_with("[system prompt]\n\n"))
    {
        if pos > 0 {
            let initial = out.remove(pos);
            out.insert(0, initial);
        }
    }
    out
}

/// Parse the unified diff that `append_diff` appends to edit/write/patch
/// tool outputs into per-file summaries. Mirrors the renderer's parseDiff;
/// tolerates the prose prefix ("edited /path" …) and the truncation tail.
/// A deleted line whose text starts with "-- " reads as a new file header —
/// the same limitation as the renderer's parser.
fn parse_file_changes(text: &str) -> Vec<types::FileChange> {
    let mut out: Vec<types::FileChange> = Vec::new();
    let mut cur: Option<(String, usize, usize, Vec<&str>)> = None;
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("--- ") {
            if let Some((path, add, del, lines)) = cur.take() {
                out.push(types::FileChange {
                    path,
                    add: add as u64,
                    del: del as u64,
                    diff: lines.join("\n"),
                });
            }
            cur = Some((path.trim().to_string(), 0, 0, vec![line]));
            continue;
        }
        if line.starts_with("+++ ") {
            if let Some((_, _, _, lines)) = cur.as_mut() {
                lines.push(line);
            }
            continue;
        }
        let Some((path, add, del, lines)) = cur.as_mut() else {
            continue; // prose before the diff block
        };
        if line.starts_with("@@") || line.starts_with(' ') || line.is_empty() {
            lines.push(line);
        } else if line.starts_with('+') {
            lines.push(line);
            *add += 1;
        } else if line.starts_with('-') {
            lines.push(line);
            *del += 1;
        } else {
            // Truncation tail ("(diff truncated, …)") or unexpected prose —
            // keep it with the diff body; the renderer tolerates it.
            lines.push(line);
        }
        let _ = path;
    }
    if let Some((path, add, del, lines)) = cur.take() {
        out.push(types::FileChange {
            path,
            add: add as u64,
            del: del as u64,
            diff: lines.join("\n"),
        });
    }
    out
}

fn session_info_from(
    row: &crate::host_store::ProjcacheRow,
    headers: &[SessionHeader],
) -> types::SessionInfo {
    let header = headers.iter().find(|header| header.id.0 == row.session_id);
    types::SessionInfo {
        id: row.session_id.clone(),
        title: row.title.clone().unwrap_or_default(),
        workspace_id: row.workspace_id.clone(),
        created_at: header
            .map(|header| format_time((header.created_at / 1000) as i64))
            .unwrap_or_default(),
        message_count: row.message_count,
        parent_id: header
            .and_then(|header| header.parent_session.clone())
            .map(|id| id.0),
        fork_point: header
            .and_then(|header| header.seed_length)
            .map(|len| len as i64),
        agent: row.agent.clone(),
        origin: row.origin.clone(),
    }
}

/// Durable write-behind of a child log; test seeds and forks share the route.
async fn persist_child_log(
    runtime: &crate::RuntimeInner,
    session_id: &str,
    parent: Option<String>,
    seed_length: Option<u64>,
    cwd: Option<String>,
    events: Vec<starriver_kernel::session::SessionEvent>,
) -> anyhow::Result<()> {
    let mut header =
        starriver_kernel::session::SessionHeader::new(SessionId(session_id.to_string()));
    header.parent_session = parent.map(SessionId);
    header.seed_length = seed_length;
    header.cwd = cwd;
    runtime
        .persistence
        .coordinator()
        .append(SessionId(session_id.to_string()), header, events)
        .await
        .map_err(|error| anyhow::anyhow!("append log: {error}"))?;
    runtime.persistence.flush().await?;
    Ok(())
}

/// Read-side durability barrier: drain the write-behind window so subsequent
/// coordinator reads see every fact already produced. Idempotent and cheap
/// when the writer is idle.
pub(crate) async fn ensure_durable(runtime: &crate::RuntimeInner) -> anyhow::Result<()> {
    runtime
        .persistence
        .flush()
        .await
        .map_err(|error| anyhow::anyhow!("persistence flush: {error}"))
}

/// Append a host meta event to a session's log, whether the session is live
/// (agent in the registry) or cold (rebuilt through persistence prepare).
pub(crate) async fn append_session_event(
    runtime: &crate::RuntimeInner,
    session_id: &str,
    event_type: &str,
    data: JsonValue,
) -> anyhow::Result<()> {
    let id = SessionId(session_id.to_string());
    if let Some(agent) = runtime.agent.registry().get(&id) {
        agent
            .session()
            .append_with(event_type, data, AppendOptions::default())?;
        return Ok(());
    }
    // A cold session may have just left the live registry with its events
    // still inside the write-behind window — drain before resuming it.
    ensure_durable(runtime).await?;
    let prepared = runtime
        .persistence
        .coordinator()
        .prepare(id, None)
        .await
        .map_err(|error| anyhow::anyhow!("prepare {session_id}: {error}"))?;
    prepared
        .session
        .append_with(event_type, data, AppendOptions::default())?;
    runtime.persistence.flush().await?;
    drop(prepared);
    Ok(())
}

/// Read a session's raw event log: the live agent's session when resident,
/// otherwise the durable log (flushed first so a just-finished run's
/// write-behind window is drained).
pub(crate) async fn session_events(
    runtime: &crate::RuntimeInner,
    session_id: &str,
) -> anyhow::Result<Vec<SessionEvent>> {
    let id = SessionId(session_id.to_string());
    if let Some(agent) = runtime.agent.registry().get(&id) {
        return Ok(agent.session().events());
    }
    ensure_durable(runtime).await?;
    let inspection = runtime
        .persistence
        .coordinator()
        .load(id)
        .map_err(|error| anyhow::anyhow!("load {session_id}: {error}"))?;
    Ok(inspection.events)
}

/// WI-144: the session's plan phase from the log fold (last `plan/mode`
/// event wins; legacy `plan/phase` sessions never activate — same semantics
/// as `plan_mode::effective_plan_mode`, over the live/cold event slice).
/// True only while the planning phase is running: the approval knob is
/// locked then, and an approved exit releases it.
async fn session_plan_planning(runtime: &crate::RuntimeInner, session_id: &str) -> bool {
    match session_events(runtime, session_id).await {
        Ok(events) => {
            let mut active = false;
            for event in &events {
                if event.event_type == crate::plan_mode::PLAN_MODE_EVENT {
                    active = event
                        .data
                        .get("active")
                        .and_then(starriver_kernel::json::JsonValue::as_bool)
                        .unwrap_or(false);
                }
            }
            active
        }
        Err(error) => {
            tracing::warn!(%session_id, %error, "plan phase fold unavailable; treating as not planning");
            false
        }
    }
}

/// WI-249: close dangling `approval/asked` audit pairs left by a previous
/// process. At boot no turn can be live, so an asked without a paired
/// decided is a request whose asker (and oneshot answerer) died with the
/// old daemon: no UI can ever answer it, and the unpaired asked would poison
/// later bridge claims (the both-absent callId pairing). Append
/// `approval/decided {outcome: cancelled, reason: daemon-restart}` to
/// restore the audit invariant ("every asked gets decided"); the next
/// continue rebuilds the transcript via the interrupted-anchor path.
/// Idempotent — a second pass finds every pair closed and appends nothing.
///
/// BUG-205: takes the persistence handle directly (NOT `&RuntimeInner`) and
/// never touches the runtime inner lock. The scan decompresses every
/// session's full log; holding the inner lock across it serialized the UI's
/// `listWorkspaces`/`listSessions` (both lock inner) and — via the boot
/// `.join()` — blocked runtime construction itself, so workspaces/sessions
/// took seconds to appear. Boot has no resident agent, so every read/append
/// here is the cold path; `execute` gates on completion separately.
pub(crate) async fn reconcile_dangling_approvals(
    persistence: &starriver_session_persistence::SqliteSessionPersistence,
) {
    if let Err(error) = persistence.flush().await {
        tracing::warn!(%error, "approval reconcile skipped: flush failed");
        return;
    }
    let headers = match persistence.coordinator().list() {
        Ok(headers) => headers,
        Err(error) => {
            tracing::warn!(%error, "approval reconcile skipped: cannot list headers");
            return;
        }
    };
    for header in headers {
        let session_id = header.id.clone();
        let events = match persistence.coordinator().load(session_id.clone()) {
            Ok(inspection) => inspection.events,
            Err(error) => {
                tracing::warn!(session = %session_id.0, %error, "approval reconcile: read failed");
                continue;
            }
        };
        let Some(id) = starriver_agent_loop::approval::dangling_approval_in(&events) else {
            continue;
        };
        let prepared = match persistence.coordinator().prepare(session_id.clone(), None).await {
            Ok(prepared) => prepared,
            Err(error) => {
                tracing::warn!(session = %session_id.0, %error, "approval reconcile: prepare failed");
                continue;
            }
        };
        let appended = prepared.session.append_with(
            "approval/decided",
            JsonValue::Object(vec![
                ("id".into(), JsonValue::String(id)),
                ("outcome".into(), JsonValue::String("cancelled".into())),
                (
                    "reason".into(),
                    JsonValue::String("daemon-restart".into()),
                ),
            ]),
            AppendOptions::default(),
        );
        match appended {
            Ok(_) => {
                if let Err(error) = persistence.flush().await {
                    tracing::warn!(session = %session_id.0, %error, "approval reconcile: flush failed");
                }
                tracing::info!(
                    session = %session_id.0,
                    "closed dangling approval pair (daemon restart)"
                );
            }
            Err(error) => tracing::warn!(session = %session_id.0, %error, "approval reconcile: append failed"),
        }
        drop(prepared);
    }
}

#[cfg(test)]
mod approval_reconcile_tests {
    //! BUG-205: the boot reconciliation closes dangling approval pairs using
    //! only the persistence handle (no runtime inner lock), and is idempotent.
    use super::*;

    fn temp_persistence() -> Arc<starriver_session_persistence::SqliteSessionPersistence> {
        Arc::new(
            starriver_session_persistence::SqliteSessionPersistence::open_with_bus(
                std::env::temp_dir().join(format!("reconcile-{}.db", uuid::Uuid::new_v4())),
                cordis_rslite::EventBus::new(),
            )
            .unwrap(),
        )
    }

    async fn seed_dangling_ask(
        persistence: &starriver_session_persistence::SqliteSessionPersistence,
        sid: &str,
        ask_id: &str,
    ) {
        let header = starriver_kernel::session::SessionHeader::new(SessionId(sid.to_string()));
        let asked = SessionEvent {
            seq: 0,
            time: 1,
            event_type: "approval/asked".into(),
            data: JsonValue::Object(vec![("id".into(), JsonValue::String(ask_id.to_string()))]),
            surface_op: None,
            source_event_seqs: vec![],
        };
        persistence
            .coordinator()
            .append(SessionId(sid.to_string()), header, vec![asked])
            .await
            .unwrap();
        persistence.flush().await.unwrap();
    }

    #[tokio::test]
    async fn reconcile_closes_dangling_ask_and_is_idempotent() {
        let persistence = temp_persistence();
        seed_dangling_ask(&persistence, "s-dangling", "ask-1").await;

        // First pass closes the pair (persistence-only; no inner lock needed).
        reconcile_dangling_approvals(&persistence).await;
        let events = persistence
            .coordinator()
            .load(SessionId("s-dangling".into()))
            .unwrap()
            .events;
        let decided = events
            .iter()
            .find(|e| e.event_type == "approval/decided")
            .expect("a decided event must be appended");
        assert_eq!(decided.data.as_str_at("id"), Some("ask-1"));
        assert_eq!(decided.data.as_str_at("outcome"), Some("cancelled"));
        assert_eq!(decided.data.as_str_at("reason"), Some("daemon-restart"));
        let n = events.len();

        // Second pass finds the pair closed and appends nothing.
        reconcile_dangling_approvals(&persistence).await;
        let events2 = persistence
            .coordinator()
            .load(SessionId("s-dangling".into()))
            .unwrap()
            .events;
        assert_eq!(events2.len(), n, "idempotent: no new events on the second pass");
    }

    // ── BUG-205 branch matrix: every read/append outcome of the scan ──

    /// Seed a session with an arbitrary event sequence (seq assigned 0..n).
    async fn seed_events(
        persistence: &starriver_session_persistence::SqliteSessionPersistence,
        sid: &str,
        events: Vec<(&str, JsonValue)>,
    ) {
        let header = starriver_kernel::session::SessionHeader::new(SessionId(sid.to_string()));
        let built: Vec<SessionEvent> = events
            .into_iter()
            .enumerate()
            .map(|(i, (ty, data))| SessionEvent {
                seq: i as u64,
                time: (i + 1) as u64,
                event_type: ty.to_string(),
                data,
                surface_op: None,
                source_event_seqs: vec![],
            })
            .collect();
        persistence
            .coordinator()
            .append(SessionId(sid.to_string()), header, built)
            .await
            .unwrap();
        persistence.flush().await.unwrap();
    }

    fn ask(id: &str) -> JsonValue {
        JsonValue::Object(vec![("id".into(), JsonValue::String(id.to_string()))])
    }

    fn decided(id: &str) -> JsonValue {
        JsonValue::Object(vec![
            ("id".into(), JsonValue::String(id.to_string())),
            ("outcome".into(), JsonValue::String("allow".into())),
        ])
    }

    fn events_of(
        persistence: &starriver_session_persistence::SqliteSessionPersistence,
        sid: &str,
    ) -> Vec<SessionEvent> {
        persistence
            .coordinator()
            .load(SessionId(sid.to_string()))
            .unwrap()
            .events
    }

    fn decided_count(events: &[SessionEvent]) -> usize {
        events.iter().filter(|e| e.event_type == "approval/decided").count()
    }

    #[tokio::test]
    async fn reconcile_leaves_an_already_decided_pair_alone() {
        let persistence = temp_persistence();
        seed_events(&persistence, "s-paired", vec![("approval/asked", ask("a")), ("approval/decided", decided("a"))]).await;
        let before = events_of(&persistence, "s-paired").len();
        reconcile_dangling_approvals(&persistence).await;
        let after = events_of(&persistence, "s-paired");
        assert_eq!(after.len(), before, "a paired ask must not gain another decided");
        assert_eq!(decided_count(&after), 1);
    }

    #[tokio::test]
    async fn reconcile_on_an_empty_store_is_a_noop() {
        let persistence = temp_persistence();
        // No sessions at all: the scan must succeed and list nothing.
        reconcile_dangling_approvals(&persistence).await;
        assert!(persistence.coordinator().list().unwrap().is_empty());
    }

    #[tokio::test]
    async fn reconcile_closes_every_dangling_session() {
        let persistence = temp_persistence();
        seed_events(&persistence, "s-one", vec![("approval/asked", ask("a1"))]).await;
        seed_events(&persistence, "s-two", vec![("approval/asked", ask("a2"))]).await;
        reconcile_dangling_approvals(&persistence).await;
        for (sid, id) in [("s-one", "a1"), ("s-two", "a2")] {
            let events = events_of(&persistence, sid);
            let d = events.iter().find(|e| e.event_type == "approval/decided").expect("decided");
            assert_eq!(d.data.as_str_at("id"), Some(id));
            assert_eq!(d.data.as_str_at("reason"), Some("daemon-restart"));
        }
    }

    #[tokio::test]
    async fn reconcile_touches_only_the_dangling_session_in_a_mix() {
        let persistence = temp_persistence();
        seed_events(&persistence, "s-dangling", vec![("approval/asked", ask("a"))]).await;
        seed_events(&persistence, "s-paired", vec![("approval/asked", ask("b")), ("approval/decided", decided("b"))]).await;
        seed_events(&persistence, "s-plain", vec![("user/message", JsonValue::Object(vec![]))]).await;
        let paired_before = events_of(&persistence, "s-paired").len();
        let plain_before = events_of(&persistence, "s-plain").len();
        reconcile_dangling_approvals(&persistence).await;
        assert_eq!(decided_count(&events_of(&persistence, "s-dangling")), 1);
        assert_eq!(events_of(&persistence, "s-paired").len(), paired_before);
        assert_eq!(events_of(&persistence, "s-plain").len(), plain_before);
    }

    #[tokio::test]
    async fn reconcile_closes_the_newest_unpaired_ask() {
        let persistence = temp_persistence();
        // a is answered; b is the newest unanswered ask → b is the dangling one.
        seed_events(&persistence, "s-seq", vec![
            ("approval/asked", ask("a")),
            ("approval/decided", decided("a")),
            ("approval/asked", ask("b")),
        ]).await;
        reconcile_dangling_approvals(&persistence).await;
        let events = events_of(&persistence, "s-seq");
        assert_eq!(decided_count(&events), 2);
        let last = events.iter().rev().find(|e| e.event_type == "approval/decided").unwrap();
        assert_eq!(last.data.as_str_at("id"), Some("b"));
    }

    #[tokio::test]
    async fn reconcile_treats_a_decided_for_another_id_as_still_dangling() {
        let persistence = temp_persistence();
        // The decided names a DIFFERENT id, so ask `a` remains unpaired.
        seed_events(&persistence, "s-mismatch", vec![("approval/asked", ask("a")), ("approval/decided", decided("other"))]).await;
        reconcile_dangling_approvals(&persistence).await;
        let events = events_of(&persistence, "s-mismatch");
        assert_eq!(decided_count(&events), 2);
        let appended = events.iter().rev().find(|e| e.event_type == "approval/decided").unwrap();
        assert_eq!(appended.data.as_str_at("id"), Some("a"));
        assert_eq!(appended.data.as_str_at("outcome"), Some("cancelled"));
    }

    #[tokio::test]
    async fn reconcile_closes_an_ask_that_carries_no_id() {
        let persistence = temp_persistence();
        // No `id` field → the fold yields the empty-string id; the pair is
        // still dangling and gets a decided with that same (empty) id.
        seed_events(&persistence, "s-noid", vec![("approval/asked", JsonValue::Object(vec![]))]).await;
        reconcile_dangling_approvals(&persistence).await;
        let events = events_of(&persistence, "s-noid");
        let d = events.iter().find(|e| e.event_type == "approval/decided").expect("decided");
        assert_eq!(d.data.as_str_at("id"), Some(""));
    }

    #[tokio::test]
    async fn reconcile_is_idempotent_across_many_sessions() {
        let persistence = temp_persistence();
        seed_events(&persistence, "s-a", vec![("approval/asked", ask("a"))]).await;
        seed_events(&persistence, "s-b", vec![("approval/asked", ask("b")), ("approval/decided", decided("b"))]).await;
        reconcile_dangling_approvals(&persistence).await;
        let a1 = events_of(&persistence, "s-a").len();
        let b1 = events_of(&persistence, "s-b").len();
        reconcile_dangling_approvals(&persistence).await;
        assert_eq!(events_of(&persistence, "s-a").len(), a1);
        assert_eq!(events_of(&persistence, "s-b").len(), b1);
    }

    #[tokio::test]
    async fn reconcile_closes_only_the_newest_when_several_asks_dangle() {
        let persistence = temp_persistence();
        // Three unpaired asks: the fold targets the NEWEST only, so exactly
        // one decided is appended (for c), not one per ask.
        seed_events(&persistence, "s-many", vec![
            ("approval/asked", ask("a")),
            ("approval/asked", ask("b")),
            ("approval/asked", ask("c")),
        ]).await;
        reconcile_dangling_approvals(&persistence).await;
        let events = events_of(&persistence, "s-many");
        assert_eq!(decided_count(&events), 1);
        let d = events.iter().find(|e| e.event_type == "approval/decided").unwrap();
        assert_eq!(d.data.as_str_at("id"), Some("c"));
    }

    #[tokio::test]
    async fn reconcile_preserves_unrelated_events() {
        let persistence = temp_persistence();
        seed_events(&persistence, "s-mixed", vec![
            ("user/message", JsonValue::Object(vec![("text".into(), JsonValue::String("hi".into()))])),
            ("approval/asked", ask("a")),
            ("tool/call", JsonValue::Object(vec![("name".into(), JsonValue::String("bash".into()))])),
        ]).await;
        reconcile_dangling_approvals(&persistence).await;
        let events = events_of(&persistence, "s-mixed");
        // The seeded non-approval events survive untouched, and exactly one
        // decided is appended. (The persistence may derive extra surface
        // rows, so assert presence of the seeds rather than a raw count.)
        assert!(events.iter().any(|e| e.event_type == "user/message"));
        assert!(events.iter().any(|e| e.event_type == "tool/call"));
        assert!(events.iter().any(|e| e.event_type == "approval/asked"));
        assert_eq!(decided_count(&events), 1);
    }

    #[tokio::test]
    async fn reconcile_tracks_a_set_of_decided_ids_to_find_the_newest_unpaired() {
        let persistence = temp_persistence();
        // b and a are answered; c (the newest) is not → c is the dangling one.
        seed_events(&persistence, "s-set", vec![
            ("approval/asked", ask("c")),
            ("approval/asked", ask("b")),
            ("approval/decided", decided("b")),
            ("approval/asked", ask("a")),
            ("approval/decided", decided("a")),
        ]).await;
        reconcile_dangling_approvals(&persistence).await;
        let events = events_of(&persistence, "s-set");
        assert_eq!(decided_count(&events), 3);
        let appended = events.iter().rev().find(|e| e.event_type == "approval/decided").unwrap();
        assert_eq!(appended.data.as_str_at("id"), Some("c"));
    }

    #[tokio::test]
    async fn reconcile_noop_when_only_decided_events_exist() {
        let persistence = temp_persistence();
        // A decided with no asked at all: nothing is dangling.
        seed_events(&persistence, "s-onlydec", vec![("approval/decided", decided("a"))]).await;
        let before = events_of(&persistence, "s-onlydec").len();
        reconcile_dangling_approvals(&persistence).await;
        assert_eq!(events_of(&persistence, "s-onlydec").len(), before);
    }

    #[tokio::test]
    async fn reconcile_closes_a_dangling_ask_even_without_turn_events() {
        let persistence = temp_persistence();
        // dangling_approval_in is a pure newest-unpaired fold; it does not
        // require an open turn, so a bare asked is still closed at boot.
        seed_events(&persistence, "s-noturn", vec![("approval/asked", ask("a"))]).await;
        reconcile_dangling_approvals(&persistence).await;
        let events = events_of(&persistence, "s-noturn");
        assert_eq!(decided_count(&events), 1);
        assert!(!events.iter().any(|e| e.event_type == "turn/start"));
    }

    #[tokio::test]
    async fn reconcile_scans_every_session_and_closes_each_dangling_pair() {
        let persistence = temp_persistence();
        // Two independent sessions, each with its own unanswered ask: the
        // boot scan iterates all headers, not just the first.
        seed_events(&persistence, "s-multi-a", vec![("approval/asked", ask("a"))]).await;
        seed_events(&persistence, "s-multi-b", vec![("approval/asked", ask("b"))]).await;
        reconcile_dangling_approvals(&persistence).await;
        assert_eq!(decided_count(&events_of(&persistence, "s-multi-a")), 1);
        assert_eq!(decided_count(&events_of(&persistence, "s-multi-b")), 1);
    }

    #[tokio::test]
    async fn reconcile_in_a_mixed_store_closes_only_the_dangling_session() {
        let persistence = temp_persistence();
        // One session already answered, one still dangling: the scan must
        // skip the paired session (continue) and close only the other.
        seed_events(&persistence, "s-mixed-done", vec![
            ("approval/asked", ask("a")),
            ("approval/decided", decided("a")),
        ]).await;
        seed_events(&persistence, "s-mixed-open", vec![("approval/asked", ask("b"))]).await;
        reconcile_dangling_approvals(&persistence).await;
        // The answered session keeps exactly its one original decided event.
        assert_eq!(decided_count(&events_of(&persistence, "s-mixed-done")), 1);
        // The dangling session gained its cancellation.
        let open = events_of(&persistence, "s-mixed-open");
        assert_eq!(decided_count(&open), 1);
        assert_eq!(open.iter().rev().find(|e| e.event_type == "approval/decided")
            .unwrap().data.as_str_at("id"), Some("b"));
    }
}

/// Cold-read ladder (spec §3.2): for every durable header with no projection
/// row, refold the log into a replacement row. Only *missing* rows participate
/// — a stale-but-present row keeps serving until a proper staleness check
/// exists (registered in the capability-alignment table; coordinator.list
/// carries no seq tail, so full validation would mean loading everything).
async fn reconcile_missing_projections(runtime: &crate::RuntimeInner) {
    if let Err(error) = ensure_durable(runtime).await {
        tracing::warn!(%error, "projection reconcile skipped: flush failed");
        return;
    }
    let headers = match runtime.persistence.coordinator().list() {
        Ok(headers) => headers,
        Err(error) => {
            tracing::warn!(%error, "projection reconcile skipped: cannot list headers");
            return;
        }
    };
    let known: std::collections::HashSet<String> = runtime
        .host_store
        .list_sessions(true)
        .into_iter()
        .map(|row| row.session_id)
        .collect();
    let missing: Vec<&SessionHeader> = headers
        .iter()
        .filter(|header| !known.contains(&header.id.0))
        .collect();
    if missing.is_empty() {
        return;
    }
    tracing::debug!(count = missing.len(), "rebuilding lost projection rows");
    for header in missing {
        let session_id = header.id.0.clone();
        let events = match runtime.persistence.coordinator().load(header.id.clone()) {
            Ok(inspection) => inspection.events,
            Err(error) => {
                tracing::warn!(session = %session_id, %error, "projection rebuild load failed");
                continue;
            }
        };
        // Sequential replay mirrors the live fold: user-pinned titles win over
        // later fallbacks; archive stores the event time or clears.
        let mut title: Option<String> = None;
        let mut title_source: Option<String> = None;
        let mut archived_at: Option<i64> = None;
        let mut message_count: u32 = 0;
        let mut watermark: i64 = 0;
        for event in &events {
            watermark = watermark.max(event.seq as i64);
            match event.event_type.as_str() {
                "session/title" => {
                    let new_title = event
                        .data
                        .get("title")
                        .and_then(|v| match v {
                            JsonValue::Null => Some(None),
                            other => other.as_str().map(|s| Some(s.to_string())),
                        })
                        .flatten();
                    let source = event
                        .data
                        .get("source")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("fallback")
                        .to_string();
                    match new_title {
                        Some(new_title) => {
                            // Precedence: user pin > provider (LLM-generated)
                            // > fallback (task-text stamp). A fallback must
                            // never override provider/user — re-stamping it
                            // with every new task text churned the sidebar
                            // title across the whole session.
                            let applies = match source.as_str() {
                                "user" => true,
                                "provider" => title_source.as_deref() != Some("user"),
                                _ => {
                                    title_source.is_none()
                                        || title_source.as_deref() == Some("fallback")
                                }
                            };
                            if applies {
                                title = Some(new_title);
                                title_source = Some(source);
                            }
                        }
                        // User-sourced null clears the pin (rename(None)).
                        None if source == "user" => {
                            title = None;
                            title_source = None;
                        }
                        None => {}
                    }
                }
                "session/archived" => {
                    archived_at = event
                        .data
                        .get("archived")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(false)
                        .then_some(event.time as i64);
                }
                "assistant/message" => message_count += 1,
                _ => {}
            }
        }
        if let Err(error) = runtime.host_store.restore_session_row(
            &session_id,
            title.as_deref(),
            title_source.as_deref(),
            archived_at,
            message_count,
            watermark,
        ) {
            tracing::warn!(session = %session_id, %error, "projection rebuild write failed");
        }
    }
}

impl HostRuntime {
    /// Test hook: create a persisted kernel session carrying a title event so
    /// admin flows (rename/archive/delete/list) have a session to operate on
    /// without needing an engine-backed execute.
    pub fn seed_test_session(&self, session_id: String, title: String) -> anyhow::Result<()> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else {
                    return Err(anyhow::anyhow!("runtime not loaded"));
                };
                let bus = runtime.bus.clone();
                let session =
                    starriver_kernel::session::Session::new(SessionId(session_id.clone()), bus);
                session.append_with(
                    "session/title",
                    JsonValue::Object(vec![
                        ("title".into(), JsonValue::String(title)),
                        ("source".into(), JsonValue::String("fallback".into())),
                    ]),
                    AppendOptions::default(),
                )?;
                runtime.persistence.flush().await?;
                Ok(())
            })
        })
        .join()
        .map_err(|_| anyhow::anyhow!("thread panicked"))??;
        Ok(())
    }

    /// Test observation hook: the durable header of a session (`cwd`,
    /// lineage), for asserting workspace-root stamping without exposing the
    /// coordinator.
    #[doc(hidden)]
    pub fn debug_session_header(&self, session_id: String) -> anyhow::Result<SessionHeader> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else {
                    return Err(anyhow::anyhow!("runtime not loaded"));
                };
                ensure_durable(runtime).await?;
                let inspection = runtime
                    .persistence
                    .coordinator()
                    .load(SessionId(session_id.clone()))
                    .map_err(|error| anyhow::anyhow!("load {session_id}: {error}"))?;
                Ok(inspection.header)
            })
        })
        .join()
        .map_err(|_| anyhow::anyhow!("thread panicked"))?
    }

    /// Test hook (like `seed_test_session`): durably persist an event batch
    /// under a full header, including lineage fields. `fork_session` shares the
    /// same persistence route through `persist_child_log`.
    #[doc(hidden)]
    pub fn seed_test_log(
        &self,
        session_id: String,
        parent: Option<String>,
        seed_length: Option<u64>,
        events: Vec<starriver_kernel::session::SessionEvent>,
    ) -> anyhow::Result<()> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else {
                    return Err(anyhow::anyhow!("runtime not loaded"));
                };
                persist_child_log(runtime, &session_id, parent, seed_length, None, events).await
            })
        })
        .join()
        .map_err(|_| anyhow::anyhow!("thread panicked"))??;
        Ok(())
    }

    pub fn list_sessions(&self, workspace_id: Option<String>) -> Vec<types::SessionInfo> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else { return vec![] };
                reconcile_missing_projections(runtime).await;
                let rows = runtime.host_store.list_sessions(false);
                let headers = runtime.persistence.coordinator().list().unwrap_or_default();
                // Sort by creation time, newest first: newly created sessions appear at the top (mirroring the UI's "+ New conversation").
                let mut infos: Vec<(u64, types::SessionInfo)> = rows
                    .into_iter()
                    .filter(|row| {
                        workspace_id
                            .as_deref()
                            .is_none_or(|wid| row.workspace_id.as_deref() == Some(wid))
                    })
                    .map(|row| {
                        let created_at = headers
                            .iter()
                            .find(|header| header.id.0 == row.session_id)
                            .map(|header| header.created_at)
                            .unwrap_or(0);
                        (created_at, session_info_from(&row, &headers))
                    })
                    .collect();
                infos.sort_by(|a, b| b.0.cmp(&a.0));
                infos.into_iter().map(|(_, info)| info).collect()
            })
        })
        .join()
        .unwrap_or_default()
    }

    /// WI-107: full-text search across persisted session payloads.
    /// Backend-agnostic (list + load traversal in the persistence query
    /// layer); newest sessions first, at most `limit` hits.
    pub fn search_session_content(&self, query: String, limit: usize) -> Vec<serde_json::Value> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else { return vec![] };
                let store = runtime.persistence.as_ref();
                match starriver_session_persistence::query::search_sessions(
                    store, &query, limit, None,
                )
                .await
                {
                    Ok(hits) => hits
                        .into_iter()
                        .map(|hit| {
                            serde_json::json!({
                                "sessionId": hit.id.0,
                                "createdAt": hit.created_at,
                                "snippet": hit.snippet,
                                "matches": hit.matches,
                            })
                        })
                        .collect(),
                    Err(error) => {
                        tracing::warn!(%error, "session content search failed");
                        vec![]
                    }
                }
            })
        })
        .join()
        .unwrap_or_default()
    }

    /// WI-101: paginated history — the last `limit` messages before (or at)
    /// `before` (a surface seq); `before=None` takes the newest page.
    /// Returns (messages, total) so the UI knows whether more exist.
    pub fn get_session_messages_paged(
        &self,
        session_id: String,
        before: Option<u64>,
        limit: usize,
    ) -> (Vec<types::ChatMessage>, usize, bool) {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else { return (vec![], 0, false) };
                match load_projection_parts(runtime, &session_id).await {
                    Ok((entries, tool_names)) => {
                        let total = entries.len();
                        let (slice, has_more) = match before {
                            Some(b) => {
                                // Entries with seq < b (exclusive of the anchor).
                                let end = entries
                                    .iter()
                                    .rposition(|e| e.seq < b)
                                    .map(|i| i + 1)
                                    .unwrap_or(0);
                                let start = end.saturating_sub(limit);
                                let slice = entries
                                    .into_iter()
                                    .enumerate()
                                    .filter(|(i, _)| *i >= start && *i < end)
                                    .map(|(_, e)| e)
                                    .collect();
                                (slice, start > 0)
                            }
                            None => {
                                let start = total.saturating_sub(limit);
                                let slice = entries
                                    .into_iter()
                                    .enumerate()
                                    .filter(|(i, _)| *i >= start)
                                    .map(|(_, e)| e)
                                    .collect();
                                (slice, start > 0)
                            }
                        };
                        // BUG-86: has_more is "older entries exist beyond this
                        // page's window" — total (entries) and messages.len()
                        // (projected rows) are different dimensions and must
                        // never be compared.
                        let msgs = project_chat_messages(slice, &tool_names);
                        (msgs, total, has_more)
                    }
                    Err(error) => {
                        tracing::warn!(session = %session_id, %error, "session history unavailable");
                        (vec![], 0, false)
                    }
                }
            })
        })
        .join()
        .unwrap_or_default()
    }

    pub fn get_session_messages(&self, session_id: String) -> Vec<types::ChatMessage> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else { return vec![] };
                match load_projection_parts(runtime, &session_id).await {
                    Ok((entries, tool_names)) => project_chat_messages(entries, &tool_names),
                    Err(error) => {
                        tracing::warn!(session = %session_id, %error, "session history unavailable");
                        vec![]
                    }
                }
            })
        })
        .join()
        .unwrap_or_default()
    }

    /// D4: sync accessor for the last `turn/end` reason — `(kind,
    /// failure_message)`. Mirrors `get_session_messages`'s thread+block_on
    /// pattern so blocking protocol handlers can classify a finished turn
    /// honestly: a breaker-ended turn is `error`, not a misleading
    /// `completed`. `None` when the session is unknown or has no turn yet.
    pub fn last_turn_end_reason(&self, session_id: &str) -> Option<(String, Option<String>)> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        let session_id = session_id.to_string();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else { return None };
                load_last_turn_end_reason(runtime, &session_id).await
            })
        })
        .join()
        .ok()
        .flatten()
    }

    /// Full-history chat archive (session.archiveMessages): the raw ledger
    /// transcript INCLUDING compaction-shadowed turns, with `compaction`
    /// marker rows at their checkpoint positions.
    pub fn get_session_archive_messages(&self, session_id: String) -> Vec<types::ChatMessage> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else { return vec![] };
                match load_archive_parts(runtime, &session_id).await {
                    Ok((entries, _compactions, tool_names)) => {
                        project_archive_chat_messages(entries, &tool_names)
                    }
                    Err(error) => {
                        tracing::warn!(session = %session_id, %error, "session archive unavailable");
                        vec![]
                    }
                }
            })
        })
        .join()
        .unwrap_or_default()
    }
    /// Chronological model-visible messages with their log seq as the id — the
    /// backtrack timeline. Content flattening mirrors `get_session_messages` so
    /// the two views stay consistent, and the cutoff argument of fork_session is
    /// expressed in these very seq values.
    pub fn get_session_timeline(&self, session_id: String) -> Vec<types::SessionMessage> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else { return vec![] };
                match load_surface_messages(runtime, &session_id).await {
                    Ok(pairs) => pairs
                        .into_iter()
                        .map(|(seq, message)| types::SessionMessage {
                            id: seq as i64,
                            role: role_str(&message.role).to_string(),
                            content: flatten_blocks(&message.content),
                        })
                        .collect(),
                    Err(error) => {
                        tracing::warn!(session = %session_id, %error, "session timeline unavailable");
                        vec![]
                    }
                }
            })
        })
        .join()
        .unwrap_or_default()
    }
    /// Fork a new thread from a durable log: copy model-visible log entries
    /// with `seq < before_msg_id` into a fresh child session (lineage lives in
    /// the header: `parent_session` + `seed_length`), land it in the parent's
    /// workspace when grouped (bare projection row otherwise), and inherit the
    /// first user text as the default title when no task is given. The cutoff
    /// currency is the timeline seq; out-of-range values clamp to [0, len].
    pub fn fork_session(
        &self,
        source_id: String,
        before_msg_id: i64,
        task: String,
    ) -> anyhow::Result<types::SessionInfo> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        let result = std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else {
                    return Err(anyhow::anyhow!("runtime not loaded"));
                };
                // Durability barrier first: the source may have just finished a
                // live run whose events are still inside the write-behind window.
                ensure_durable(runtime).await?;
                let inspection = runtime
                    .persistence
                    .coordinator()
                    .load(SessionId(source_id.clone()))
                    .map_err(|error| anyhow::anyhow!("load source {source_id}: {error}"))?;
                let cutoff = ((before_msg_id.max(0)) as usize).min(inspection.events.len());
                let seed = inspection.events[..cutoff].to_vec();

                // Default title falls back to the first user text in the cut.
                let inherited_title = seed
                    .iter()
                    .find(|event| event.event_type == "user/message")
                    .and_then(|event| KernelMessage::from_json(event.data.clone()).ok())
                    .map(|message| flatten_blocks(&message.content))
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or_else(|| "Forked conversation".into());
                let effective_task = if task.trim().is_empty() {
                    inherited_title
                } else {
                    task
                };

                let child = uuid::Uuid::new_v4().to_string();
                let message_count = {
                    let probe = starriver_kernel::session::Session::new(
                        SessionId(child.clone()),
                        cordis_rslite::EventBus::new(),
                    )
                    .with_header(starriver_kernel::session::SessionHeader::new(SessionId(
                        child.clone(),
                    )))
                    .map_err(|error| anyhow::anyhow!("probe header: {error}"))?
                    .with_seed(seed.clone())
                    .map_err(|error| anyhow::anyhow!("probe seed: {error}"))?;
                    probe.surface().nodes.len() as u32
                };

                persist_child_log(
                    runtime,
                    &child,
                    Some(source_id.clone()),
                    Some(seed.len() as u64),
                    inspection.header.cwd.clone(),
                    seed,
                )
                .await?;

                let parent_row = runtime.host_store.get(&source_id);
                let parent_workspace = parent_row.as_ref().and_then(|row| row.workspace_id.clone());
                let parent_agent = parent_row.as_ref().and_then(|row| row.agent.clone());
                match parent_workspace.as_deref() {
                    Some(workspace) => runtime
                        .host_store
                        .attach_session(workspace, &child)
                        .map_err(|error| anyhow::anyhow!("attach forked child: {error}"))?,
                    None => runtime
                        .host_store
                        .ensure_session_row(&child)
                        .map_err(|error| anyhow::anyhow!("register forked child: {error}"))?,
                }

                Ok(types::SessionInfo {
                    id: child,
                    title: truncate_title(&effective_task, 40),
                    workspace_id: parent_workspace,
                    created_at: format_time(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0),
                    ),
                    message_count,
                    parent_id: Some(source_id),
                    // The clamped cutoff — the same value the header
                    // persists and list_sessions reads back (BUG-64).
                    fork_point: Some(cutoff as i64),
                    agent: parent_agent,
                    origin: None,
                })
            })
        })
        .join()
        .map_err(|_| anyhow::anyhow!("thread panicked"))??;
        Ok(result)
    }
    #[api_method("session.delete", permissions = ["session:write"])]
    pub fn delete_session(&self, session_id: String) -> anyhow::Result<()> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        let sid = session_id.clone();
        // BUG-13: deletion failures propagate — the UI must not be told a
        // session is gone when the durable log or host store kept it.
        // NotFound stays Ok (deleting an unknown id is idempotent).
        let outcome: anyhow::Result<()> = std::thread::spawn(move || {
            handle.block_on(async {
                // Terminal teardown runs AFTER the lock is released: kill is
                // bounded-quiescent (up to ~1.5s per terminal) and must not
                // stall every other API call behind the runtime lock.
                let terminal_service = {
                    let l = inner.lock().await;
                    let Some(ref runtime) = *l else {
                        return Ok(());
                    };
                    if let Err(e) = runtime
                        .persistence
                        .coordinator()
                        .remove(SessionId(sid.clone()))
                    {
                        match e {
                            starriver_session_persistence::coordinator::CoordinatorError::Persistence(
                                starriver_kernel::persistence::PersistenceError::NotFound(_),
                            ) => {}
                            other => return Err(anyhow::anyhow!("remove session log: {other}")),
                        }
                    }
                    runtime
                        .host_store
                        .delete_session(&sid)
                        .map_err(|e| anyhow::anyhow!("remove session metadata: {e}"))?;
                    Some(Arc::clone(&runtime.agent.terminal_service))
                };
                // The session is deleted; its background terminals have no
                // reason to exist (owner destroyed => terminals reclaimed).
                // Fail-open: a reclaim failure does not roll back the deletion.
                if let Some(terminals) = terminal_service {
                    let killed = terminals.kill_owner(&sid);
                    if killed > 0 {
                        tracing::info!(session = %sid, killed, "background terminals reaped on session delete");
                    }
                }
                Ok(())
            })
        })
        .join()
        .map_err(|_| anyhow::anyhow!("delete thread panicked"))?;
        // WI-214: the trace-epoch map kept one entry per session id forever —
        // a slow unbounded leak in a long-running daemon (the map is shared
        // with plugin_kernel's `TraceSnapContext.epochs` via `Arc::clone`, so
        // this single removal reclaims both views). Reclaim the entry only
        // after the durable log + metadata are confirmed gone.
        if outcome.is_ok() {
            self.trace_epochs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&session_id);
        }
        outcome
    }

    /// /name: name the current session (Some sets an override title, None clears back to task-derived).
    #[api_method("session.rename", permissions = ["session:write"])]
    pub fn rename_session(&self, session_id: String, title: Option<String>) -> anyhow::Result<()> {
        if let Some(title) = title.as_ref() {
            if crate::host_store::HostStore::is_reserved_group_name(title) {
                return Err(anyhow::anyhow!(
                    "`{title}` is a reserved sidebar name — pick another title"
                ));
            }
        }
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                if let Some(ref runtime) = *l {
                    // None clears the override: a user-sourced title event with
                    // a null title unpins the row so task-derived fallback
                    // titles apply again (mirrors /name's documented contract).
                    let title_event = match title {
                        Some(title) => JsonValue::String(title),
                        None => JsonValue::Null,
                    };
                    let _ = append_session_event(
                        runtime,
                        &session_id,
                        "session/title",
                        JsonValue::Object(vec![
                            ("title".into(), title_event),
                            ("source".into(), JsonValue::String("user".into())),
                        ]),
                    )
                    .await;
                }
            })
        })
        .join()
        .ok();
        Ok(())
    }

    /// /archive: soft-archive the session (hidden from the default list, restorable via /unarchive, no physical deletion).
    #[api_method("session.archive", permissions = ["session:write"])]
    pub fn archive_session(&self, session_id: String) -> anyhow::Result<()> {
        self.set_session_archived(session_id, true)
    }

    /// /unarchive: restore an archived session.
    #[api_method("session.unarchive", permissions = ["session:write"])]
    pub fn unarchive_session(&self, session_id: String) -> anyhow::Result<()> {
        self.set_session_archived(session_id, false)
    }

    /// /attachWorkspace: re-home a session under a live workspace — the
    /// recovery path for sessions orphaned by workspace deletion — and
    /// unarchive it, so it renders again in the target workspace group.
    #[api_method("session.attachWorkspace", permissions = ["session:write"])]
    pub fn attach_session_workspace(
        &self,
        session_id: String,
        workspace_id: String,
    ) -> anyhow::Result<()> {
        self.unarchive_session(session_id.clone())?;
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                match l.as_ref() {
                    Some(runtime) => runtime
                        .host_store
                        .attach_session(&workspace_id, &session_id)
                        .map_err(|e| anyhow::anyhow!("attach failed: {e}"))?,
                    // A skipped attach used to be a silent Ok — the caller's
                    // restore click would vanish without effect.
                    None => return Err(anyhow::anyhow!("runtime not loaded")),
                }
                Ok::<(), anyhow::Error>(())
            })
        })
        .join()
        .map_err(|_| anyhow::anyhow!("thread panicked"))?
    }

    fn set_session_archived(&self, session_id: String, archived: bool) -> anyhow::Result<()> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        let sid = session_id.clone();
        let outcome: anyhow::Result<()> = std::thread::spawn(move || {
            handle.block_on(async {
                // Kill runs outside the lock: kill_owner is bounded-quiescent,
                // so we must not hold the runtime lock waiting for children to exit.
                let (result, terminal_service) = {
                    let l = inner.lock().await;
                    match l.as_ref() {
                        Some(runtime) => {
                            let result = append_session_event(
                                runtime,
                                &session_id,
                                "session/archived",
                                JsonValue::Object(vec![
                                    ("archived".into(), JsonValue::Bool(archived)),
                                ]),
                            )
                            .await
                            .map_err(|e| anyhow::anyhow!("archive event failed: {e}"));
                            // Archive = the user deliberately ends the session:
                            // reclaim the background terminals too (terminal state
                            // is not persisted anyway, so nothing is lost).
                            // Unarchive does not revive them.
                            let terminals = if archived && result.is_ok() {
                                Some(Arc::clone(&runtime.agent.terminal_service))
                            } else {
                                None
                            };
                            (result, terminals)
                        }
                        None => (Err(anyhow::anyhow!("runtime not loaded")), None),
                    }
                };
                if let Some(terminals) = terminal_service {
                    let killed = terminals.kill_owner(&sid);
                    if killed > 0 {
                        tracing::info!(session = %sid, killed, "background terminals reaped on session archive");
                    }
                }
                result
            })
        })
        .join()
        .map_err(|_| anyhow::anyhow!("thread panicked"))?;
        outcome
    }

    /// Data source for the /unarchive picker: archived sessions only.
    pub fn list_archived_sessions(&self) -> Vec<types::SessionInfo> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else { return vec![] };
                reconcile_missing_projections(runtime).await;
                let rows = runtime.host_store.list_sessions(true);
                let headers = runtime.persistence.coordinator().list().unwrap_or_default();
                let mut infos: Vec<(u64, types::SessionInfo)> = rows
                    .into_iter()
                    .filter(|row| row.archived_at.is_some())
                    .map(|row| {
                        let created_at = headers
                            .iter()
                            .find(|header| header.id.0 == row.session_id)
                            .map(|header| header.created_at)
                            .unwrap_or(0);
                        (created_at, session_info_from(&row, &headers))
                    })
                    .collect();
                infos.sort_by(|a, b| b.0.cmp(&a.0));
                infos.into_iter().map(|(_, info)| info).collect()
            })
        })
        .join()
        .unwrap_or_default()
    }

    pub fn list_workspaces(&self) -> Vec<types::WorkspaceInfo> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else { return vec![] };
                runtime
                    .host_store
                    .list_workspaces()
                    .into_iter()
                    .map(|workspace| types::WorkspaceInfo {
                        id: workspace.id,
                        path: workspace.path,
                        title: workspace.title,
                        created_at: format_time(workspace.created_at / 1000),
                        pinned_at: workspace.pinned_at,
                        session_ids: workspace.session_ids,
                    })
                    .collect()
            })
        })
        .join()
        .unwrap_or_default()
    }

    fn workspace_info(&self, id: String) -> Option<types::WorkspaceInfo> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let runtime = (*l).as_ref()?;
                runtime
                    .host_store
                    .list_workspaces()
                    .into_iter()
                    .find(|workspace| workspace.id == id)
                    .map(|workspace| types::WorkspaceInfo {
                        id: workspace.id,
                        path: workspace.path,
                        title: workspace.title,
                        created_at: format_time(workspace.created_at / 1000),
                        pinned_at: workspace.pinned_at,
                        session_ids: workspace.session_ids,
                    })
            })
        })
        .join()
        .ok()
        .flatten()
    }

    pub fn create_workspace(&self, path: String) -> anyhow::Result<types::WorkspaceInfo> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        let id = std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else {
                    return Err(anyhow::anyhow!("runtime not loaded"));
                };
                let (id, _) = runtime
                    .host_store
                    .resolve_workspace(&path)
                    .map_err(|e| anyhow::anyhow!(e))?;
                Ok::<_, anyhow::Error>(id)
            })
        })
        .join()
        .map_err(|_| anyhow::anyhow!("thread panicked"))??;
        self.workspace_info(id)
            .ok_or_else(|| anyhow::anyhow!("workspace not found"))
    }

    pub fn rename_workspace(&self, id: String, title: String) -> anyhow::Result<()> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        // Validation errors (empty title / unknown id) propagate to the caller.
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                match l.as_ref() {
                    Some(runtime) => runtime
                        .host_store
                        .rename_workspace(&id, &title)
                        .map_err(|e| anyhow::anyhow!(e)),
                    None => Err(anyhow::anyhow!("runtime not loaded")),
                }
            })
        })
        .join()
        .map_err(|_| anyhow::anyhow!("thread panicked"))?
    }

    /// Sidebar pin-to-top toggle: pinned workspaces sort above the rest
    /// (newest pin first); the ordering lives in host_store's list query.
    #[api_method("workspaces.pin", permissions = ["workspaces:write"])]
    pub fn set_workspace_pinned(&self, workspace_id: String, pinned: bool) -> anyhow::Result<()> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                match l.as_ref() {
                    Some(runtime) => runtime
                        .host_store
                        .set_workspace_pinned(&workspace_id, pinned)
                        .map_err(|e| anyhow::anyhow!(e)),
                    None => Err(anyhow::anyhow!("runtime not loaded")),
                }
            })
        })
        .join()
        .map_err(|_| anyhow::anyhow!("thread panicked"))?
    }

    #[api_method("workspaces.delete", permissions = ["workspaces:write"])]
    pub fn delete_workspace(&self, workspace_id: String) -> anyhow::Result<()> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        let result = std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                if let Some(ref runtime) = *l {
                    runtime
                        .host_store
                        .delete_workspace(&workspace_id)
                        .map_err(|e| anyhow::anyhow!("{e}"))
                } else {
                    Ok(())
                }
            })
        })
        .join()
        .map_err(|e| anyhow::anyhow!("thread panicked: {e:?}"))?;
        result
    }

    /// UI worktree-isolation toggle (`/worktree`): `Some(flag)` overrides the
    /// agent's profile default for the runs that follow; the effective flag is
    /// read per execute. Until `execute` carries isolation per call, this is
    /// the toggle's whole state.
    pub fn get_worktree_status(&self, cwd: String) -> types::WorktreeStatus {
        let s = starriver_tools::worktree::status(std::path::Path::new(&cwd));
        types::WorktreeStatus {
            is_repo: s.is_repo,
            branch: s.branch,
            is_worktree: s.is_worktree,
            worktree_path: s.worktree_path.map(|p| p.to_string_lossy().into_owned()),
            dirty: s.dirty,
        }
    }
}

#[cfg(test)]
mod projection_tests {
    //! Pure-function boundary matrix for the Option 2 projection (duration derivation + per-turn token folding + doneTs).

    fn project(entries: Vec<SurfaceEntry>) -> Vec<types::ChatMessage> {
        project_with(entries, HashMap::new())
    }

    #[test]
    fn turn_end_error_surfaces_as_system_row() {
        // The failed turn's reason (kind=error + failure.message) must project into a system row;
        // otherwise failures vanish on history reload and consecutive failed inputs get mis-merged into one bubble.
        let failure = JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("error".into())),
            (
                "failure".into(),
                JsonValue::Object(vec![(
                    "message".into(),
                    JsonValue::String("Insufficient balance (code 1113)".into()),
                )]),
            ),
        ]);
        let entries = vec![
            user_entry(1),
            SurfaceEntry {
                seq: 9,
                time: 2,
                event_type: "turn/end".into(),
                usage: None,
                message: None,
                meta: None,
                data: JsonValue::Object(vec![("reason".into(), failure)]),
            },
        ];
        let out = project(entries);
        assert!(
            out.iter()
                .any(|m| m.role == "system" && m.content.contains("Insufficient balance")),
            "failed turn must surface its error: {out:?}"
        );
        // Completed turns add no system row.
        let completed = JsonValue::Object(vec![(
            "reason".into(),
            JsonValue::Object(vec![("kind".into(), JsonValue::String("completed".into()))]),
        )]);
        let ok = project(vec![
            user_entry(1),
            SurfaceEntry {
                seq: 10,
                time: 3,
                event_type: "turn/end".into(),
                usage: None,
                message: None,
                meta: None,
                data: completed,
            },
        ]);
        assert!(
            ok.iter().all(|m| m.role != "system"),
            "completed turn must not add a system row: {ok:?}"
        );
    }

    // ── Compaction checkpoints in the projections (2026-10-26) ──

    #[test]
    fn compacted_turns_stay_in_display_projection() {
        // Compaction checkpoints land as a user/message Replace; the kernel
        // surface fold drops the whole replaced range from nodes — that is
        // model-window semantics. The Desktop transcript contract is "never
        // delete rows": display_seq_order must revive that range's seqs, while
        // the single tool/result stand-in from tool-result prune keeps shadowing
        // the original (else stand-in + original would render twice).
        use starriver_kernel::session::{AppendOptions, Session as KernelSession, SurfaceOp};
        let session = KernelSession::new(
            starriver_kernel::session::SessionId("s".into()),
            cordis_rslite::EventBus::new(),
        );
        let append = |session: &KernelSession, kind: &str, op: Option<SurfaceOp>| {
            session
                .append_with(
                    kind,
                    JsonValue::Object(Vec::new()),
                    AppendOptions {
                        surface_op: op,
                        source_event_seqs: Vec::new(),
                    },
                )
                .expect("append");
        };
        append(&session, "user/message", Some(SurfaceOp::Append)); // 0 — 被压缩
        append(&session, "assistant/message", Some(SurfaceOp::Append)); // 1 — 被压缩
        append(&session, "tool/result", Some(SurfaceOp::Append)); // 2 — 被压缩
        append(&session, "tool/result", Some(SurfaceOp::Append)); // 3 — 被 prune 替身遮蔽
        append(
            &session,
            "tool/result",
            Some(SurfaceOp::Replace { start: 3, end: 3 }),
        ); // 4 替身
        append(
            &session,
            "user/message",
            Some(SurfaceOp::Replace { start: 0, end: 2 }),
        ); // 5 检查点
        let events = session.events();
        let by_seq: HashMap<u64, &SessionEvent> = events.iter().map(|e| (e.seq, e)).collect();
        assert_eq!(display_seq_order(&session, &by_seq), vec![0, 1, 2, 4, 5]);
    }

    fn compaction_entry(seq: u64, summary: &str) -> SurfaceEntry {
        SurfaceEntry {
            seq,
            time: 100,
            event_type: "compaction/summary".into(),
            data: JsonValue::Object(vec![("summary".into(), JsonValue::String(summary.into()))]),
            usage: None,
            message: None,
            meta: None,
        }
    }

    #[test]
    fn compaction_checkpoint_surfaces_as_fold_row_after_reload() {
        // The live stream adds the fold row via UiEvent::Compaction; history
        // reload must re-emit it (role "compaction") or the checkpoint
        // vanishes from the chat transcript once the session is re-opened.
        let out = project(vec![
            user_entry(1),
            compaction_entry(5, "## Primary Request and Intent\n\n压缩摘要"),
            assistant_entry(6, "压缩后的回答", None),
        ]);
        let row = out
            .iter()
            .find(|m| m.role == "compaction")
            .expect("compaction checkpoint must project into a fold row");
        assert!(row.content.contains("Primary Request and Intent"));
        // Prose after the checkpoint still renders.
        assert!(out
            .iter()
            .any(|m| m.role == "assistant" && m.content == "压缩后的回答"));
        // Empty-summary bookkeeping checkpoints stay silent.
        let quiet = project(vec![compaction_entry(5, "  ")]);
        assert!(quiet.iter().all(|m| m.role != "compaction"));
    }

    #[test]
    fn compaction_checkpoint_shows_in_trajectory() {
        let entries = project_trace(vec![
            trace_user(1, "继续"),
            compaction_entry(5, "## Primary Request and Intent\n\n压缩摘要"),
        ]);
        let row = entries
            .iter()
            .find(|e| e.text.contains("context compaction"))
            .expect("trace must show the compaction checkpoint");
        assert_eq!(row.kind, "context");
        assert!(row.text.contains("压缩摘要"));
    }

    fn project_with(
        entries: Vec<SurfaceEntry>,
        tool_names: HashMap<String, String>,
    ) -> Vec<types::ChatMessage> {
        project_chat_messages(entries, &tool_names)
    }

    use super::*;
    use starriver_kernel::llm::{CallId, MessageId, MessageSource};

    fn assistant_message(text: &str) -> Option<KernelMessage> {
        Some(KernelMessage {
            id: MessageId("m".into()),
            role: MessageRole::Assistant,
            content: vec![ContentBlock::Text(text.into())],
            source: MessageSource::Model {
                provider: "p".into(),
                model: "m".into(),
                replay_state: None,
            },
        })
    }

    fn tool_call_message() -> Option<KernelMessage> {
        Some(KernelMessage {
            id: MessageId("m".into()),
            role: MessageRole::Assistant,
            content: vec![ContentBlock::ToolCall {
                id: CallId("c".into()),
                name: Some("bash".into()),
                arguments: JsonValue::Object(Vec::new()),
            }],
            source: MessageSource::Model {
                provider: "p".into(),
                model: "m".into(),
                replay_state: None,
            },
        })
    }

    #[test]
    fn user_image_blocks_project_to_markdown_refs() {
        // WI-1 P1: reference blocks (post-P0 logs) render back as markdown
        // image lines so the transcript keeps showing the image; blocks
        // without a fileId (legacy inline) stay dropped.
        let image_with_ref = SurfaceEntry {
            seq: 0,
            time: 1,
            event_type: "user/message".into(),
            usage: None,
            data: JsonValue::Null,
            message: Some(KernelMessage {
                id: MessageId("m".into()),
                role: MessageRole::User,
                content: vec![
                    ContentBlock::Text("look at this".into()),
                    ContentBlock::Image {
                        attachment: JsonValue::Object(vec![
                            ("fileId".into(), JsonValue::String("sha256:abc123".into())),
                            ("mediaType".into(), JsonValue::String("image/png".into())),
                            ("summary".into(), JsonValue::String("报表".into())),
                        ]),
                    },
                ],
                source: MessageSource::user(),
            }),
            meta: None,
        };
        let legacy_inline = SurfaceEntry {
            seq: 1,
            time: 2,
            event_type: "user/message".into(),
            usage: None,
            data: JsonValue::Null,
            message: Some(KernelMessage {
                id: MessageId("m2".into()),
                role: MessageRole::User,
                content: vec![ContentBlock::Image {
                    attachment: JsonValue::Object(vec![(
                        "url".into(),
                        JsonValue::String("data:image/png;base64,AAAA".into()),
                    )]),
                }],
                source: MessageSource::user(),
            }),
            meta: None,
        };
        let out = project(vec![image_with_ref, legacy_inline]);
        let texts: Vec<&str> = out.iter().map(|m| m.content.as_str()).collect();
        // 2026-11-13 phantom-turn fix: text + image merge into ONE user row —
        // each user row anchors a turn, so a split row would open a phantom
        // turn per attachment. The image ref must still survive in the row.
        assert_eq!(out.len(), 1, "multimodal user input is a single row: {texts:?}");
        assert!(
            texts[0].starts_with("look at this")
                && texts[0].contains("![图片 image/png](sha256:abc123)"),
            "{texts:?}"
        );
    }

    fn user_entry(time: u64) -> SurfaceEntry {
        SurfaceEntry {
            seq: 0,
            time,
            event_type: "user/message".into(),
            usage: None,
            data: JsonValue::Null,
            message: Some(KernelMessage {
                id: MessageId("m".into()),
                role: MessageRole::User,
                content: vec![ContentBlock::Text("task".into())],
                source: MessageSource::user(),
            }),
            meta: None,
        }
    }

    fn assistant_entry(time: u64, text: &str, usage: Option<(u64, u64)>) -> SurfaceEntry {
        SurfaceEntry {
            seq: 0,
            time,
            event_type: "assistant/message".into(),
            data: JsonValue::Null,
            usage,
            message: assistant_message(text),
            meta: None,
        }
    }

    fn anchor_entry(time: u64, usage: (u64, u64)) -> SurfaceEntry {
        SurfaceEntry {
            seq: 0,
            time,
            event_type: "assistant/message".into(),
            data: JsonValue::Null,
            usage: Some(usage),
            message: None,
            meta: None,
        }
    }

    fn end_entry(time: u64) -> SurfaceEntry {
        SurfaceEntry {
            seq: 0,
            time,
            event_type: "turn/end".into(),
            data: JsonValue::Null,
            usage: None,
            message: None,
            meta: None,
        }
    }

    // ── File-change summary (pure projection) ──

    fn tool_result_entry(time: u64, call_id: &str, text: &str, is_error: bool) -> SurfaceEntry {
        SurfaceEntry {
            seq: 0,
            time,
            event_type: "tool/result".into(),
            data: JsonValue::Null,
            usage: None,
            message: Some(KernelMessage {
                id: MessageId("m".into()),
                role: MessageRole::User,
                content: vec![ContentBlock::ToolResult {
                    call_id: CallId(call_id.into()),
                    content: vec![ContentBlock::Text(text.into())],
                    is_error,
                }],
                source: MessageSource::user(),
            }),
            meta: None,
        }
    }

    fn names(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(c, n)| (c.to_string(), n.to_string()))
            .collect()
    }

    const EDIT_OUTPUT: &str = "edited /tmp/a.txt\n\n--- /tmp/a.txt\n+++ /tmp/a.txt\n@@ -1,2 +1,2 @@\n old\n-old line\n+new line\n more";

    // ── Trajectory projection (project_trace_entries) ──

    use crate::types::SessionTraceEntry;

    fn project_trace(entries: Vec<SurfaceEntry>) -> Vec<SessionTraceEntry> {
        project_trace_entries(entries, &HashMap::new())
    }

    fn trace_user(time: u64, text: &str) -> SurfaceEntry {
        SurfaceEntry {
            seq: 0,
            time,
            event_type: "user/message".into(),
            usage: None,
            data: JsonValue::Null,
            message: Some(KernelMessage {
                id: MessageId("m".into()),
                role: MessageRole::User,
                content: vec![ContentBlock::Text(text.into())],
                source: MessageSource::user(),
            }),
            meta: None,
        }
    }

    fn trace_assistant(
        time: u64,
        blocks: Vec<ContentBlock>,
        turn: Option<u32>,
        usage: Option<(u64, u64)>,
        meta: Option<SurfaceMeta>,
    ) -> SurfaceEntry {
        SurfaceEntry {
            seq: 7,
            time,
            event_type: "assistant/message".into(),
            data: JsonValue::Null,
            usage,
            message: Some(KernelMessage {
                id: MessageId("m".into()),
                role: MessageRole::Assistant,
                content: blocks,
                source: MessageSource::Model {
                    provider: "p".into(),
                    model: "m".into(),
                    replay_state: None,
                },
            }),
            meta,
        }
    }

    fn header_entry(
        seq: u64,
        reason: &str,
        system: &str,
        provider: &str,
        model: &str,
    ) -> SurfaceEntry {
        SurfaceEntry {
            seq,
            time: seq * 10,
            event_type: "request/header".into(),
            data: JsonValue::Null,
            usage: None,
            message: None,
            meta: Some(SurfaceMeta {
                header_reason: Some(reason.into()),
                system: Some(system.into()),
                provider: Some(provider.into()),
                model: Some(model.into()),
                ..Default::default()
            }),
        }
    }

    fn plugin_entry_with_form(
        plugin: &str,
        form: Option<starriver_kernel::llm::ContextForm>,
        text: &str,
    ) -> SurfaceEntry {
        SurfaceEntry {
            seq: 0,
            time: 900,
            event_type: "user/message".into(),
            usage: None,
            data: JsonValue::Null,
            message: Some(KernelMessage {
                id: MessageId("mp".into()),
                role: MessageRole::User,
                content: vec![ContentBlock::Text(text.into())],
                source: MessageSource::Plugin {
                    plugin: plugin.into(),
                    form,
                },
            }),
            meta: None,
        }
    }

    #[test]
    fn trace_header_reason_change_gets_changed_label() {
        let out = project_trace(vec![header_entry(1, "change", "SYS", "prov", "mod")]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, "system");
        assert!(
            out[0].text.starts_with("[system prompt (changed)]"),
            "{}",
            out[0].text
        );
        assert!(out[0].text.contains("SYS"));
        assert_eq!(out[0].seq, 1.0);
        assert_eq!(out[0].time_ms, 10.0);
    }

    #[test]
    fn trace_header_without_system_text_still_renders_default() {
        // Host-side merge drops headers without a system string, but the pure
        // projection tolerates an empty one (belt and braces).
        let out = project_trace(vec![header_entry(1, "initial", "", "p", "m")]);
        assert_eq!(out[0].text, "[system prompt]\n\n");
    }

    #[test]
    fn trace_assistant_without_turn_step_still_renders() {
        let out = project_trace(vec![trace_assistant(
            1_000,
            vec![ContentBlock::Text("ok".into())],
            None,
            None,
            None,
        )]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, "assistant");
        assert_eq!(out[0].text, "ok");
        assert_eq!(out[0].turn, None);
        assert_eq!(out[0].step, None);
    }

    #[test]
    fn trace_meta_fields_flow_into_assistant_rows() {
        let meta = SurfaceMeta {
            turn: Some(2),
            step: Some(3),
            first_chunk_ms: Some(1_200),
            step_start_ms: Some(1_100),
            provider: Some("deepseek".into()),
            model: Some("deepseek-chat".into()),
            ..Default::default()
        };
        let out = project_trace(vec![trace_assistant(
            1_500,
            vec![ContentBlock::Text("done".into())],
            Some(2),
            Some((100, 20)),
            Some(meta),
        )]);
        assert_eq!(out[0].turn, Some(2.0));
        assert_eq!(out[0].step, Some(3.0));
        assert_eq!(out[0].provider.as_deref(), Some("deepseek"));
        assert_eq!(out[0].model.as_deref(), Some("deepseek-chat"));
        assert_eq!(out[0].input_tokens, Some(100.0));
        assert_eq!(out[0].output_tokens, Some(20.0));
        // TTFT = first chunk (1200) − step start (1100); duration = append (1500) − first chunk.
        assert_eq!(out[0].ttft_ms, Some(100.0));
        assert_eq!(out[0].duration_ms, Some(300.0));
    }

    #[test]
    fn trace_first_chunk_without_step_start_zeroes_ttft() {
        let meta = SurfaceMeta {
            first_chunk_ms: Some(1_200),
            step_start_ms: None,
            ..Default::default()
        };
        let out = project_trace(vec![trace_assistant(
            1_500,
            vec![ContentBlock::Text("x".into())],
            Some(1),
            None,
            Some(meta),
        )]);
        assert_eq!(
            out[0].ttft_ms,
            Some(0.0),
            "no step/start anchor → TTFT baseline 0"
        );
        assert_eq!(out[0].duration_ms, Some(300.0));
    }

    #[test]
    fn trace_usage_applies_only_to_assistant_text_rows() {
        let out = project_trace(vec![trace_assistant(
            1_000,
            vec![
                ContentBlock::Reasoning("think".into()),
                ContentBlock::Text("answer".into()),
            ],
            Some(1),
            Some((50, 10)),
            None,
        )]);
        assert_eq!(out[0].kind, "thinking");
        assert_eq!(
            out[0].input_tokens, None,
            "reasoning row must not carry usage"
        );
        assert_eq!(out[1].input_tokens, Some(50.0));
    }

    #[test]
    fn trace_tool_result_ok_and_turn_step() {
        let e = SurfaceEntry {
            seq: 9,
            time: 2_000,
            event_type: "tool/result".into(),
            data: JsonValue::Null,
            usage: None,
            message: Some(KernelMessage {
                id: MessageId("m".into()),
                role: MessageRole::User,
                content: vec![ContentBlock::ToolResult {
                    call_id: CallId("c".into()),
                    content: vec![ContentBlock::Text("out".into())],
                    is_error: false,
                }],
                source: MessageSource::user(),
            }),
            meta: Some(SurfaceMeta {
                turn: Some(1),
                step: Some(2),
                ..Default::default()
            }),
        };
        let out = project_trace(vec![e]);
        assert_eq!(out[0].kind, "tool_result");
        assert_eq!(out[0].tool_ok, Some(true), "success side of the red line");
        assert_eq!(out[0].tool_output.as_deref(), Some("out"));
        assert_eq!(out[0].turn, Some(1.0));
        assert_eq!(out[0].step, Some(2.0));
    }

    /// WI-265: a tool/result SurfaceEntry with arbitrary event data (the
    /// presentation meta lives in `data.meta`, persisted by append_tool_result).
    fn trace_tool_result_with_data(data: JsonValue, role: MessageRole) -> SurfaceEntry {
        SurfaceEntry {
            seq: 9,
            time: 2_000,
            event_type: "tool/result".into(),
            data,
            usage: None,
            message: Some(KernelMessage {
                id: MessageId("m".into()),
                role,
                content: vec![ContentBlock::ToolResult {
                    call_id: CallId("c".into()),
                    content: vec![ContentBlock::Text("out".into())],
                    is_error: false,
                }],
                source: MessageSource::user(),
            }),
            meta: None,
        }
    }

    #[test]
    fn trace_tool_result_surfaces_persisted_presentation_meta() {
        let meta = serde_json::json!({
            "ui": { "plugin": "starpaper", "resource": "ui/widgets/paper.html", "title": "Paper" }
        });
        // Both row-building sites: the user-role tool block loop and the generic
        // block match (non-user role carrying a ToolResult block).
        for role in [MessageRole::User, MessageRole::Assistant] {
            let e = trace_tool_result_with_data(
                JsonValue::Object(vec![("meta".into(), JsonValue::from_serde_json(meta.clone()))]),
                role,
            );
            let out = project_trace(vec![e]);
            assert_eq!(out[0].kind, "tool_result");
            assert_eq!(out[0].meta, Some(meta.clone()), "role {role:?}");
        }
    }

    #[test]
    fn trace_tool_result_without_meta_keeps_json_shape() {
        let out = project_trace(vec![trace_tool_result_with_data(JsonValue::Null, MessageRole::User)]);
        assert_eq!(out[0].meta, None);
        let json = serde_json::to_value(&out[0]).unwrap();
        assert!(json.get("meta").is_none(), "absent meta must not appear in the JSON");
    }

    #[test]
    fn trace_meta_is_opaque_and_only_from_tool_result_events() {
        // Non-object meta passes through verbatim — the host never judges the
        // shape; the renderer's metaUiWidgetSpec guards it.
        let e = trace_tool_result_with_data(
            JsonValue::Object(vec![("meta".into(), JsonValue::String("opaque".into()))]),
            MessageRole::User,
        );
        assert_eq!(project_trace(vec![e])[0].meta, Some(serde_json::json!("opaque")));
        // A stray data.meta on a non-tool/result event must not leak onto rows.
        let mut a = trace_assistant(1_000, vec![ContentBlock::Text("hi".into())], None, None, None);
        a.data = JsonValue::Object(vec![(
            "meta".into(),
            JsonValue::from_serde_json(serde_json::json!({ "ui": {} })),
        )]);
        assert!(project_trace(vec![a]).iter().all(|r| r.meta.is_none()));
    }

    #[test]
    fn archive_compaction_marks_carry_no_meta() {
        let mark = SurfaceEntry {
            seq: 5,
            time: 1_000,
            event_type: "compaction/summary".into(),
            data: JsonValue::Object(vec![
                ("summary".into(), JsonValue::String("folded".into())),
                ("meta".into(), JsonValue::from_serde_json(serde_json::json!({ "ui": {} }))),
            ]),
            usage: None,
            message: None,
            meta: None,
        };
        let (rows, compactions) = project_archive_trace(vec![mark], &HashMap::new());
        assert_eq!(compactions, 1);
        assert!(rows.iter().all(|r| r.meta.is_none()), "compaction marks never carry tool meta");
    }

    #[test]
    fn trace_tool_call_prefers_inline_name_over_registry() {
        let inline = SurfaceEntry {
            seq: 1,
            time: 1_000,
            event_type: "assistant/message".into(),
            data: JsonValue::Null,
            usage: None,
            message: Some(KernelMessage {
                id: MessageId("m".into()),
                role: MessageRole::Assistant,
                content: vec![ContentBlock::ToolCall {
                    id: CallId("c1".into()),
                    name: Some("bash".into()),
                    arguments: JsonValue::Object(Vec::new()),
                }],
                source: MessageSource::Model {
                    provider: "p".into(),
                    model: "m".into(),
                    replay_state: None,
                },
            }),
            meta: None,
        };
        let mut registry = HashMap::new();
        registry.insert("c1".to_string(), "should-not-win".to_string());
        let out = project_trace_entries(vec![inline], &registry);
        assert_eq!(out[0].tool_name.as_deref(), Some("bash"));
    }

    #[test]
    fn trace_context_notice_and_formless_variants() {
        let notice = plugin_entry_with_form(
            "approval-policy",
            Some(starriver_kernel::llm::ContextForm::Notice {
                summary: "workspace-write".into(),
            }),
            "ignored body",
        );
        let formless = plugin_entry_with_form("time-context", None, "time body");
        let out = project_trace(vec![notice, formless]);
        assert_eq!(out[0].kind, "context");
        assert_eq!(out[0].text, "[approval-policy] workspace-write");
        assert_eq!(out[0].tool_name.as_deref(), Some("approval-policy"));
        assert_eq!(
            out[1].text, "[time-context]",
            "formless falls back to bare tag"
        );
    }

    #[test]
    fn trace_context_snapshot_renders_sections() {
        let e = plugin_entry_with_form(
            "runtime-context",
            Some(starriver_kernel::llm::ContextForm::Snapshot {
                sections: vec![
                    starriver_kernel::llm::ContextSnapshotSection {
                        name: "workspace".into(),
                        text: "/tmp/demo".into(),
                    },
                    starriver_kernel::llm::ContextSnapshotSection {
                        name: "sandbox".into(),
                        text: "workspace-write".into(),
                    },
                ],
                truncated: false,
                budget_bytes: 0,
                composed_bytes: 0,
            }),
            "fallback",
        );
        let out = project_trace(vec![e]);
        assert!(out[0].text.contains("[runtime-context]"));
        assert!(out[0].text.contains("## workspace\n/tmp/demo"));
        assert!(out[0].text.contains("## sandbox\nworkspace-write"));
    }

    #[test]
    fn trace_skips_usage_anchors_and_turn_ends() {
        let out = project_trace(vec![anchor_entry(1_600, (5, 5)), end_entry(1_700)]);
        assert!(out.is_empty(), "message-less entries produce no trace rows");
    }

    #[test]
    fn trace_second_user_message_opens_second_turn() {
        let out = project_trace(vec![
            trace_user(1_000, "first"),
            trace_assistant(
                1_100,
                vec![ContentBlock::Text("a".into())],
                None,
                None,
                None,
            ),
            trace_user(2_000, "second"),
        ]);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].kind, "user");
        assert_eq!(out[2].kind, "user");
    }

    #[test]
    fn trace_registry_miss_yields_empty_tool_name() {
        let e = SurfaceEntry {
            seq: 1,
            time: 1_000,
            event_type: "assistant/message".into(),
            data: JsonValue::Null,
            usage: None,
            message: Some(KernelMessage {
                id: MessageId("m".into()),
                role: MessageRole::Assistant,
                content: vec![ContentBlock::ToolCall {
                    id: CallId("unknown".into()),
                    name: None,
                    arguments: JsonValue::Object(Vec::new()),
                }],
                source: MessageSource::Model {
                    provider: "p".into(),
                    model: "m".into(),
                    replay_state: None,
                },
            }),
            meta: None,
        };
        let out = project_trace(vec![e]);
        assert_eq!(
            out[0].tool_name.as_deref(),
            Some(""),
            "registry miss degrades to empty, not panic"
        );
    }

    #[test]
    fn trace_initial_system_prompt_is_hoisted_to_the_front() {
        // Real ledger order: the first request/header lands AFTER turn 1's
        // user message (it is written at first-request time, not session
        // creation). The projection must still pin it to the top, while a
        // later "(changed)" header keeps its chronological position.
        let user_before_header = trace_user(1_000, "u1");
        let header = SurfaceEntry {
            seq: 9,
            time: 1_500,
            event_type: "request/header".into(),
            data: JsonValue::Null,
            usage: None,
            message: None,
            meta: Some(SurfaceMeta {
                header_reason: Some("initial".into()),
                system: Some("You are Starriver.".into()),
                ..Default::default()
            }),
        };
        let changed = SurfaceEntry {
            seq: 20,
            time: 2_500,
            event_type: "request/header".into(),
            data: JsonValue::Null,
            usage: None,
            message: None,
            meta: Some(SurfaceMeta {
                header_reason: Some("change".into()),
                system: Some("You are Starriver, v2.".into()),
                ..Default::default()
            }),
        };
        let entries = vec![
            user_before_header,
            trace_assistant(
                1_400,
                vec![ContentBlock::Text("a".into())],
                None,
                None,
                None,
            ),
            header,
            trace_assistant(
                2_000,
                vec![ContentBlock::Text("b".into())],
                None,
                None,
                None,
            ),
            changed,
        ];
        let out = project_trace(entries);
        assert_eq!(out[0].kind, "system");
        assert!(out[0].text.contains("You are Starriver."));
        assert!(
            !out[0].text.contains("changed"),
            "initial label, not the change one"
        );
        // The changed header stays mid-stream where it happened.
        let changed_pos = out.iter().position(|e| e.text.contains("v2")).unwrap();
        assert!(
            changed_pos > 1,
            "changed header keeps chronology, at {}",
            changed_pos
        );
        // Assistant rows keep their relative order after the hoist.
        let texts: Vec<&str> = out
            .iter()
            .filter(|e| e.kind == "assistant")
            .map(|e| e.text.as_str())
            .collect();
        assert_eq!(texts, vec!["a", "b"]);
    }

    #[test]
    fn trace_plugin_snapshot_user_messages_project_as_context_not_user() {
        let out = project_trace(vec![
            plugin_entry_with_form(
                "runtime-context",
                Some(starriver_kernel::llm::ContextForm::Snapshot {
                    sections: vec![starriver_kernel::llm::ContextSnapshotSection {
                        name: "workspace".into(),
                        text: "/tmp/demo".into(),
                    }],
                    truncated: false,
                    budget_bytes: 0,
                    composed_bytes: 0,
                }),
                "snapshot body",
            ),
            trace_user(1_000, "real user input"),
        ]);
        assert_eq!(
            out[0].kind, "context",
            "plugin snapshot is context, not user"
        );
        assert_eq!(out[1].kind, "user", "real user input follows");
    }

    #[test]
    fn plugin_context_user_messages_are_not_user_content() {
        // runtime-context snapshots / time-context samples are model-visible
        // plumbing messages: keep them out of the history timeline and skip them
        // for the turn-start anchor, which must land on real user input.
        fn plugin_entry(time: u64, text: &str) -> SurfaceEntry {
            SurfaceEntry {
                seq: 0,
                time,
                event_type: "user/message".into(),
                usage: None,
                message: Some(KernelMessage {
                    id: MessageId("m".into()),
                    role: MessageRole::User,
                    content: vec![ContentBlock::Text(text.into())],
                    source: MessageSource::Plugin {
                        plugin: "time-context".into(),
                        form: None,
                    },
                }),
                meta: None,
                data: JsonValue::Null,
            }
        }

        let entries = vec![
            plugin_entry(1_000, "Time sampled while preparing turn 1, step 1: x"),
            user_entry(1_100),
            assistant_entry(1_500, "done", None),
        ];
        let out = project(entries);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].role, "user");
        assert_eq!(out[0].content, "task");
        assert_eq!(out[1].role, "assistant");
    }

    #[test]
    fn reasoning_blocks_project_as_thinking_rows() {
        let entries = vec![SurfaceEntry {
            seq: 0,
            time: 1_000,
            event_type: "assistant/message".into(),
            usage: None,
            message: Some(KernelMessage {
                id: MessageId("m".into()),
                role: MessageRole::Assistant,
                content: vec![
                    ContentBlock::Reasoning("先看目录结构".into()),
                    ContentBlock::Text("看完了".into()),
                ],
                source: MessageSource::Model {
                    provider: "p".into(),
                    model: "m".into(),
                    replay_state: None,
                },
            }),
            meta: None,
            data: JsonValue::Null,
        }];
        let out = project(entries);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].role, "thinking");
        assert_eq!(out[0].content, "先看目录结构");
        assert_eq!(out[1].role, "assistant");
    }

    #[test]
    fn file_changes_fold_and_backfill_to_final_piece() {
        let entries = vec![
            user_entry(1_000),
            tool_result_entry(1_100, "c1", EDIT_OUTPUT, false),
            assistant_entry(1_200, "all done", Some((50, 20))),
            end_entry(1_400),
        ];
        let out = project_with(entries, names(&[("c1", "edit")]));
        let last = out.last().unwrap();
        let files = last.file_changes.as_ref().expect("汇总回填最终文本 piece");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "/tmp/a.txt");
        assert_eq!((files[0].add, files[0].del), (1, 1));
        assert!(files[0].diff.starts_with("--- /tmp/a.txt"));
        assert!(files[0].diff.contains("@@ -1,2 +1,2 @@"));
    }

    #[test]
    fn non_edit_tools_and_failed_edits_are_ignored() {
        let entries = vec![
            user_entry(1_000),
            tool_result_entry(1_050, "c-bash", EDIT_OUTPUT, false),
            tool_result_entry(1_060, "c-edit", EDIT_OUTPUT, true),
            assistant_entry(1_100, "done", None),
            end_entry(1_300),
        ];
        let out = project_with(entries, names(&[("c-bash", "bash"), ("c-edit", "edit")]));
        assert!(out.last().unwrap().file_changes.is_none());
    }

    #[test]
    fn same_file_latest_edit_wins() {
        let entries = vec![
            user_entry(1_000),
            tool_result_entry(1_050, "c1", EDIT_OUTPUT, false),
            tool_result_entry(
                1_100,
                "c2",
                "edited /tmp/a.txt\n\n--- /tmp/a.txt\n+++ /tmp/a.txt\n@@ -1 +1 @@\n-x\n+y\n",
                false,
            ),
            assistant_entry(1_200, "done", None),
            end_entry(1_400),
        ];
        let out = project_with(entries, names(&[("c1", "edit"), ("c2", "edit")]));
        let files = out.last().unwrap().file_changes.as_ref().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!((files[0].add, files[0].del), (1, 1));
        assert!(files[0].diff.contains("-x"));
    }

    #[test]
    fn parser_tolerates_prose_and_truncation_tail() {
        let text = "written: /tmp/big.txt (20480 bytes)\n\n--- /tmp/big.txt\n+++ /tmp/big.txt\n@@ -0,0 +1,3 @@\n+a\n+b\n(diff truncated, 20480 bytes total)";
        let changes = parse_file_changes(text);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "/tmp/big.txt");
        assert_eq!((changes[0].add, changes[0].del), (2, 0));
        assert!(changes[0].diff.contains("diff truncated"));
    }

    #[test]
    fn parser_returns_empty_for_non_diff_text() {
        assert!(parse_file_changes("edited /tmp/a.txt").is_empty());
        assert!(parse_file_changes("").is_empty());
    }

    #[test]
    fn pure_tool_turn_stays_hidden_without_a_text_piece() {
        // Decision 3: a pure tool turn (no text piece) shows no summary even if it has changes.
        let entries = vec![
            user_entry(1_000),
            tool_result_entry(1_100, "c1", EDIT_OUTPUT, false),
            end_entry(1_300),
        ];
        let out = project_with(entries, names(&[("c1", "edit")]));
        assert!(out.iter().all(|m| m.file_changes.is_none()));
    }

    #[test]
    fn empty_log_projects_nothing() {
        assert!(project(vec![]).is_empty());
    }

    #[test]
    fn full_turn_folds_usage_duration_and_done_ts_across_steps() {
        let out = project(vec![
            user_entry(1_000),
            assistant_entry(1_100, "step one", Some((100, 40))),
            assistant_entry(1_200, "all done", Some((50, 20))),
            end_entry(1_500),
        ]);
        assert_eq!(out.len(), 3, "user + 两步文本");
        let last = out.last().unwrap();
        assert_eq!(last.content, "all done");
        let usage = last.usage.as_ref().expect("回合汇总挂最终文本 piece");
        assert_eq!((usage.input_tokens, usage.output_tokens), (150, 60));
        assert_eq!(last.duration_ms, Some(500));
        assert_eq!(last.done_ts, Some(1_500));
        // Pieces of intermediate steps do not carry the turn summary.
        assert!(out[1].usage.is_none() && out[1].duration_ms.is_none() && out[1].done_ts.is_none());
    }

    #[test]
    fn unfinished_turn_has_no_meta() {
        // Turn without turn/end (log truncated after an interruption): duration/tokens/completion time are all omitted.
        let out = project(vec![
            user_entry(1_000),
            assistant_entry(1_100, "partial", Some((10, 5))),
        ]);
        let last = out.last().unwrap();
        assert!(last.usage.is_none());
        assert!(last.duration_ms.is_none());
        assert!(last.done_ts.is_none());
    }

    #[test]
    fn legacy_messages_keep_duration_but_hide_tokens() {
        // Legacy sessions: assistant/message without usage (decision 5: drop tokens, keep duration).
        let out = project(vec![
            user_entry(1_000),
            assistant_entry(1_100, "old reply", None),
            end_entry(1_400),
        ]);
        let last = out.last().unwrap();
        assert!(last.usage.is_none(), "存量无 usage,Token 段隐藏");
        assert_eq!(last.duration_ms, Some(400));
        assert_eq!(last.done_ts, Some(1_400));
    }

    #[test]
    fn usage_anchor_counts_without_rendering() {
        // A usage anchor (empty content) produces no piece but still counts toward the turn summary.
        let out = project(vec![
            user_entry(1_000),
            anchor_entry(1_050, (30, 10)),
            assistant_entry(1_100, "reply", None),
            end_entry(1_300),
        ]);
        assert_eq!(out.len(), 2, "锚点不渲染");
        let usage = out.last().unwrap().usage.as_ref().unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (30, 10));
    }

    #[test]
    fn consecutive_turns_stay_isolated() {
        let out = project(vec![
            user_entry(1_000),
            assistant_entry(1_100, "first", Some((10, 5))),
            end_entry(1_200),
            user_entry(2_000),
            assistant_entry(2_100, "second", Some((20, 7))),
            end_entry(2_300),
        ]);
        assert_eq!(out.len(), 4);
        let first = &out[1];
        let second = &out[3];
        assert_eq!(first.usage.as_ref().unwrap().input_tokens, 10);
        assert_eq!(second.usage.as_ref().unwrap().input_tokens, 20);
        assert_eq!(first.duration_ms, Some(200));
        assert_eq!(second.duration_ms, Some(300));
        assert_eq!(first.done_ts, Some(1_200));
        assert_eq!(second.done_ts, Some(2_300));
    }

    #[test]
    fn missing_user_start_still_folds_usage_and_done() {
        // fork/seed sessions may lack a preceding user/message: duration is hidden, usage/doneTs still apply.
        let out = project(vec![
            assistant_entry(1_100, "seeded reply", Some((10, 5))),
            end_entry(1_400),
        ]);
        let last = out.last().unwrap();
        assert!(last.duration_ms.is_none());
        assert!(last.usage.is_some());
        assert_eq!(last.done_ts, Some(1_400));
    }

    #[test]
    fn backwards_clock_saturates_duration_to_zero() {
        let out = project(vec![
            user_entry(2_000),
            assistant_entry(2_100, "reply", Some((1, 1))),
            end_entry(1_000),
        ]);
        assert_eq!(out.last().unwrap().duration_ms, Some(0));
    }

    #[test]
    fn tool_pieces_carry_no_turn_meta() {
        let entries = vec![
            user_entry(1_000),
            SurfaceEntry {
                seq: 0,
                time: 1_100,
                event_type: "assistant/message".into(),
                usage: Some((10, 5)),
                message: tool_call_message(),
                meta: None,
                data: JsonValue::Null,
            },
            end_entry(1_500),
        ];
        let out = project(entries);
        assert_eq!(out.len(), 2, "user piece + 纯工具轮的 tool piece");
        let tool = &out[1];
        assert_eq!(tool.role, "tool");
        assert!(tool.usage.is_none() && tool.duration_ms.is_none() && tool.done_ts.is_none());
    }
}

impl HostRuntime {
    /// Plan confirmation (plan fold): records the approved exit —
    /// `plan/mode {active: false}` — and releases the read-only pairing
    /// (`sandbox/mode → workspace-write`). Subsequent turns' fold no longer
    /// renders the `plan:policy` section or re-stamps read-only. Runs through
    /// the live/cold append helper, so it works while the agent is alive and
    /// after it was disposed (the UI shows the card after turn end).
    #[api_method("session.confirmPlan", permissions = ["session:write"])]
    pub fn confirm_plan(&self, session_id: String) -> anyhow::Result<()> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                if let Some(ref runtime) = *l {
                    let _ = append_session_event(
                        runtime,
                        &session_id,
                        crate::plan_mode::PLAN_MODE_EVENT,
                        starriver_kernel::json::JsonValue::Object(vec![(
                            "active".into(),
                            starriver_kernel::json::JsonValue::Bool(false),
                        )]),
                    )
                    .await;
                    // Sandbox release: respect a folded danger-full-access (a
                    // review-card preset that landed before this legacy
                    // confirm) — Plan's allowed set covers it; otherwise the
                    // conservative workspace-write release.
                    let sandbox = if let Some(agent) =
                        runtime.agent.registry().get(&SessionId(session_id.clone()))
                    {
                        match starriver_kernel::sandbox::effective_sandbox_mode(agent.session()) {
                            Some(starriver_kernel::sandbox::SandboxMode::DangerFullAccess) => {
                                "danger-full-access"
                            }
                            _ => "workspace-write",
                        }
                    } else {
                        "workspace-write"
                    };
                    let _ = append_session_event(
                        runtime,
                        &session_id,
                        "sandbox/mode",
                        JsonValue::Object(vec![("mode".into(), JsonValue::String(sandbox.into()))]),
                    )
                    .await;
                }
            })
        })
        .join()
        .ok();
        Ok(())
    }
}

impl HostRuntime {
    /// Approval mode switch: append an approval/policy event to the given session.
    /// mode: "manual" | "accept-edits" | "auto" | "bypass"
    /// Under Plan the approval knob is locked to Manual — but only while the
    /// session's plan is in the planning phase. The lock follows the SESSION's
    /// `plan/mode` fold (WI-144), not the deployment default: once the plan
    /// review is approved (or confirm_plan releases the pairing), the user's
    /// next-turn choice is the authority.
    #[api_method("session.setApprovalMode", permissions = ["session:write"])]
    pub fn set_approval_mode(&self, session_id: String, mode: String) -> anyhow::Result<()> {
        use starriver_agent_loop::approval::ApprovalMode;
        let m = ApprovalMode::parse(&mode)
            .ok_or_else(|| anyhow::anyhow!("unknown approval mode `{mode}`"))?;
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        let result = std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else {
                    return Ok(());
                };
                if session_plan_planning(runtime, &session_id).await {
                    return Err(anyhow::anyhow!(
                        "approval mode is locked to `manual` while the session's plan is in planning"
                    ));
                }
                let _ = crate::sessions::append_session_event(
                    runtime,
                    &session_id,
                    "approval/policy",
                    starriver_kernel::json::JsonValue::Object(vec![(
                        "policy".into(),
                        starriver_kernel::json::JsonValue::String(m.as_str().into()),
                    )]),
                )
                .await;
                Ok(())
            })
        })
        .join()
        .unwrap_or_else(|_| Ok(()));
        result
    }

    /// Permission preset switch (permission-presets parity): append BOTH
    /// knob events — `sandbox/mode` and `approval/policy` — for the preset's
    /// (sandbox, approval) bundle. Presets are the only sanctioned way to
    /// select DangerFullAccess from a client; the high-risk confirmation gate
    /// lives in the UI, not here.
    #[api_method("session.setPermissionPreset", permissions = ["session:write"])]
    pub fn set_permission_preset(&self, session_id: String, preset: String) -> anyhow::Result<()> {
        let p = crate::permission_presets::parse(&preset)
            .ok_or_else(|| anyhow::anyhow!("unknown permission preset `{preset}`"))?;
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        let result = std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else {
                    return Ok(());
                };
                // Same session-phase lock as set_approval_mode (WI-144): the
                // review card's preset write must land once the plan is approved.
                if session_plan_planning(runtime, &session_id).await {
                    return Err(anyhow::anyhow!(
                        "permissions are locked by plan mode (sandbox managed per turn, approval locked to `manual`)"
                    ));
                }
                let _ = crate::sessions::append_session_event(
                    runtime,
                    &session_id,
                    "sandbox/mode",
                    starriver_kernel::json::JsonValue::Object(vec![(
                        "mode".into(),
                        starriver_kernel::json::JsonValue::String(p.sandbox.as_str().into()),
                    )]),
                )
                .await;
                let _ = crate::sessions::append_session_event(
                    runtime,
                    &session_id,
                    "approval/policy",
                    starriver_kernel::json::JsonValue::Object(vec![(
                        "policy".into(),
                        starriver_kernel::json::JsonValue::String(p.approval.as_str().into()),
                    )]),
                )
                .await;
                // WI-250: the switch supersedes a still-waiting ask — resolve
                // it as Cancelled so the agent retries under the NEW policy
                // (bypass re-runs allowed, manual re-asks) instead of the
                // preset change dangling behind a decision the user has
                // implicitly taken over. No pending request → no-op.
                let _ = runtime
                    .agent
                    .approval_bridge
                    .cancel_session_pending(&session_id);
                Ok(())
            })
        })
        .join()
        .unwrap_or_else(|_| Ok(()));
        result
    }

    /// Fold the session's permission knobs (live or cold) and resolve them
    /// against the preset table: `{sandbox, approval, preset}` where `preset`
    /// is a table name or the derived `custom` state. Unavailable sessions
    /// yield null knobs (the picker renders its seed).
    #[api_method("session.getPermission", permissions = ["session:read"])]
    pub fn get_permission(&self, session_id: String) -> anyhow::Result<serde_json::Value> {
        use starriver_agent_loop::approval::ApprovalMode;
        use starriver_kernel::sandbox::SandboxMode;
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        Ok(std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else {
                    return serde_json::json!({ "sandbox": null, "approval": null, "preset": null });
                };
                let (sandbox, approval) = match crate::sessions::session_events(runtime, &session_id).await {
                    Ok(events) => {
                        // Same last-wins folds the kernel uses, over the
                        // event slice (live log and cold store agree).
                        let mut sandbox = None;
                        let mut approval = None;
                        for event in &events {
                            match event.event_type.as_str() {
                                "sandbox/mode" => {
                                    if let Some(m) = event.data.as_str_at("mode") {
                                        sandbox = SandboxMode::parse(m);
                                    }
                                }
                                "approval/policy" => {
                                    if let Some(m) = event.data.as_str_at("policy") {
                                        approval = ApprovalMode::parse(m);
                                    }
                                }
                                _ => {}
                            }
                        }
                        (sandbox, approval)
                    }
                    Err(error) => {
                        tracing::warn!(session = %session_id, %error, "permission fold unavailable");
                        (None, None)
                    }
                };
                serde_json::json!({
                    "sandbox": sandbox.map(|m| m.as_str()),
                    "approval": approval.map(|m| m.as_str()),
                    "preset": crate::permission_presets::derive_preset(sandbox, approval),
                })
            })
        })
        .join()
        .unwrap_or_else(|_| serde_json::json!({ "sandbox": null, "approval": null, "preset": null })))
    }

    /// WI-16: list a session's remembered approval rules (`approval/rule`
    /// events), revoked rules flagged. Live and cold sessions both resolve;
    /// an unavailable session yields an empty list (timeline parity).
    #[api_method("approval.listRules", permissions = ["session:read"])]
    pub fn list_approval_rules(&self, session_id: String) -> anyhow::Result<serde_json::Value> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        Ok(std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else {
                    return serde_json::json!([]);
                };
                match crate::sessions::session_events(runtime, &session_id).await {
                    Ok(events) => approval_rules_json(&events),
                    Err(error) => {
                        tracing::warn!(session = %session_id, %error, "approval rules unavailable");
                        serde_json::json!([])
                    }
                }
            })
        })
        .join()
        .unwrap_or_else(|_| serde_json::json!([])))
    }

    /// WI-247: the session's pending approval, reconstructed from the audit
    /// log (newest `approval/asked` without a paired `approval/decided`,
    /// open turn only). This is the UI re-alignment face: a client that
    /// missed the live `approvalRequested` relay (reconnect gap, session
    /// switch, app reload) queries this instead of staying deaf while the
    /// engine waits. The in-memory oneshot remains the only answering
    /// channel — `approval.respond` still settles a reported-pending request
    /// only when the bridge actually holds it; a stale report (the asker
    /// process died) fails with `APPROVAL_NOT_PENDING` and the caller clears
    /// its panel.
    #[api_method("approval.pendingState", permissions = ["approval:respond"])]
    pub fn approval_pending_state(&self, session_id: String) -> anyhow::Result<serde_json::Value> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        Ok(std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else {
                    return serde_json::json!({ "pending": false });
                };
                let pending = match crate::sessions::session_events(runtime, &session_id).await {
                    Ok(events) => starriver_agent_loop::approval::pending_approval_in(&events),
                    Err(error) => {
                        tracing::warn!(session = %session_id, %error, "pending approval unavailable");
                        None
                    }
                };
                match pending {
                    Some(p) => serde_json::json!({
                        "pending": true,
                        "sessionId": session_id,
                        "requestId": p.id,
                        "toolName": p.tool_name,
                        "arguments": p.arguments,
                        "reason": p.reason,
                        "callId": p.call_id,
                        "askedAtMs": p.asked_at_ms,
                    }),
                    None => serde_json::json!({ "pending": false, "sessionId": session_id }),
                }
            })
        })
        .join()
        .unwrap_or_else(|_| serde_json::json!({ "pending": false })))
    }

    /// WI-16: revoke a remembered approval rule by id (appends
    /// `approval/rule-revoked`); the rule stops auto-approving immediately.
    #[api_method("approval.revokeRule", permissions = ["session:write"])]
    pub fn revoke_approval_rule(
        &self,
        session_id: String,
        rule_id: String,
    ) -> anyhow::Result<bool> {
        let inner = self.inner.clone();
        let handle = self.runtime_handle.clone();
        std::thread::spawn(move || {
            handle.block_on(async {
                let l = inner.lock().await;
                let Some(ref runtime) = *l else {
                    return Err(anyhow::anyhow!("runtime not loaded"));
                };
                // Validate against the current fold (live or cold)…
                let events = crate::sessions::session_events(runtime, &session_id).await?;
                let known = starriver_agent_loop::approval::approval_rules_in(&events)
                    .iter()
                    .any(|rule| rule.id == rule_id && !rule.revoked);
                if !known {
                    return Ok(false);
                }
                // …then append the revocation through the same live-or-cold
                // path every other host meta event uses.
                crate::sessions::append_session_event(
                    runtime,
                    &session_id,
                    "approval/rule-revoked",
                    JsonValue::Object(vec![("id".into(), JsonValue::String(rule_id.clone()))]),
                )
                .await?;
                Ok(true)
            })
        })
        .join()
        .map_err(|_| anyhow::anyhow!("revoke rule worker panicked"))?
    }
}

/// Protocol JSON for a remembered-rule fold.
fn approval_rules_json(events: &[SessionEvent]) -> serde_json::Value {
    serde_json::Value::Array(
        starriver_agent_loop::approval::approval_rules_in(events)
            .iter()
            .map(|rule| {
                serde_json::json!({
                    "id": rule.id,
                    "tool": rule.tool,
                    "kind": rule.kind,
                    "prefix": rule.prefix,
                    "command": rule.command,
                    "revoked": rule.revoked,
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod delete_tests {
    use crate::testutil::with_temp_home;
    use crate::HostRuntime;

    /// BUG-13: deleting an unknown id stays Ok (idempotent — the NotFound
    /// branch of the propagated error path), and the error channels now
    /// exist for real persistence failures to surface through.
    #[test]
    fn delete_unknown_session_is_idempotent_ok() {
        with_temp_home(|_home| {
            let host = HostRuntime::new(None).expect("host boots");
            host.delete_session("no-such-session".into())
                .expect("unknown id deletes cleanly");
        });
    }

    /// WI-214: the trace-epoch map (shared with plugin_kernel's
    /// `TraceSnapContext.epochs` via `Arc::clone`) must not retain an entry for
    /// a deleted session — otherwise a long-running daemon accumulates one
    /// entry per session id forever (a slow unbounded leak).
    #[test]
    fn delete_session_reclaims_trace_epoch_entry() {
        with_temp_home(|_home| {
            let host = HostRuntime::new(None).expect("host boots");
            host.bump_trace_epoch("wi214-gone");
            host.bump_trace_epoch("wi214-live");
            assert_eq!(host.trace_epoch("wi214-gone"), 1);
            host.delete_session("wi214-gone".into())
                .expect("delete succeeds (idempotent even if never materialized)");
            assert_eq!(
                host.trace_epoch("wi214-gone"),
                0,
                "deleted session's epoch entry must be reclaimed"
            );
            assert_eq!(
                host.trace_epoch("wi214-live"),
                1,
                "an unrelated session's epoch entry must survive"
            );
        });
    }
}

impl crate::HostRuntime {
    /// Current projection generation (open-turn snapshot stream): a client
    /// epoch that differs from this triggers a full re-pull.
    pub fn trace_epoch(&self, session_id: &str) -> u64 {
        *self
            .trace_epochs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .unwrap_or(&0)
    }

    /// Incremented after compaction/fork/rollback (the manual compact path;
    /// in-run auto-compaction is bumped by the relay on a Compaction event).
    pub fn bump_trace_epoch(&self, session_id: &str) {
        let mut map = self.trace_epochs.lock().unwrap_or_else(|e| e.into_inner());
        let next = map.get(session_id).copied().unwrap_or(0) + 1;
        map.insert(session_id.to_string(), next);
    }
}

#[cfg(test)]
mod trace_snapshot_tests {
    use super::*;

    fn entry(event_type: &str, seq: u64) -> SurfaceEntry {
        SurfaceEntry {
            seq,
            time: seq,
            event_type: event_type.into(),
            data: JsonValue::Null,
            usage: None,
            message: None,
            meta: None,
        }
    }

    /// Slice semantics: cut from the last user/message (inclusive); the
    /// request/header after it is included (the turn header rides the turn);
    /// turn_index = the count of preceding user entries.
    #[test]
    fn open_turn_slice_cuts_at_last_user_message_and_counts_turns() {
        let entries = vec![
            entry("request/header", 1),
            entry("user/message", 2),
            entry("assistant/message", 3),
            entry("user/message", 4),
            entry("request/header", 5),
            entry("tool/call", 6),
        ];
        let (turn_index, slice) = open_turn_slice(entries).expect("slice");
        assert_eq!(turn_index, 1, "第二回合（0-based）");
        assert_eq!(slice.len(), 3, "user(4) + header(5) + tool/call(6)");
        assert_eq!(slice[0].seq, 4);
        assert_eq!(slice[2].seq, 6);
    }

    /// No user entry (turn not started / injection only) → no snapshot.
    #[test]
    fn open_turn_slice_without_user_message_is_none() {
        let entries = vec![entry("request/header", 1), entry("context/message", 2)];
        assert!(open_turn_slice(entries).is_none());
    }
}

// Multimodal user input projects as ONE row per view (2026-11-13 phantom-turn
// fix): text + image attachments merge into a single user row, because both
// frontend views anchor a turn on every user row.
#[cfg(test)]
mod multimodal_user_row_tests {
    use super::*;

    fn user_entry(seq: u64, content_json: &str) -> SurfaceEntry {
        let data = JsonValue::from_json_str(&format!(
            r#"{{"id":"m{seq}","role":"user","source":{{"kind":"user"}},"content":{content_json}}}"#
        ))
        .expect("message json");
        let message = KernelMessage::from_json(data).expect("decode message");
        SurfaceEntry {
            seq,
            time: seq * 1000,
            event_type: "user/message".into(),
            data: JsonValue::Null,
            usage: None,
            message: Some(message),
            meta: None,
        }
    }

    fn entry(event_type: &str, seq: u64) -> SurfaceEntry {
        SurfaceEntry {
            seq,
            time: seq * 1000,
            event_type: event_type.into(),
            data: JsonValue::Null,
            usage: None,
            message: None,
            meta: None,
        }
    }

    #[test]
    fn chat_projection_merges_text_and_image_into_one_user_row() {
        let e = user_entry(
            9,
            r#"[{"type":"text","text":"看看这个截图"},{"type":"image","attachment":{"fileId":"sha256:abc","mediaType":"image/webp"}}]"#,
        );
        let rows = display_pieces("user", &e.message.as_ref().unwrap().content, e.time);
        assert_eq!(rows.len(), 1, "text + image must be one display row");
        assert_eq!(rows[0].role, "user");
        assert!(rows[0].content.starts_with("看看这个截图"));
        assert!(rows[0].content.contains("![图片 image/webp](sha256:abc)"));
    }

    #[test]
    fn trace_projection_merges_text_and_image_into_one_user_row() {
        let e = user_entry(
            9,
            r#"[{"type":"text","text":"看看这个截图"},{"type":"image","attachment":{"fileId":"sha256:abc","mediaType":"image/webp"}}]"#,
        );
        let rows = project_trace_entries(vec![e], &HashMap::new());
        let user_rows: Vec<_> = rows.iter().filter(|r| r.kind == "user").collect();
        assert_eq!(user_rows.len(), 1, "one user row anchors exactly one turn");
        assert!(user_rows[0].text.starts_with("看看这个截图"));
        assert!(user_rows[0].text.contains("![图片 image/webp](sha256:abc)"));
    }

    #[test]
    fn tool_result_feedback_rows_are_not_user_rows() {
        // The kernel feeds tool results back as user-role messages; they carry
        // ToolResult blocks only and must keep their tool rows (never anchor a
        // turn, never render as user prose).
        let e = user_entry(
            12,
            r#"[{"type":"tool-result","toolCallId":"c1","content":[{"type":"text","text":"out"}],"isError":false}]"#,
        );
        let rows = display_pieces("user", &e.message.as_ref().unwrap().content, e.time);
        assert!(rows.iter().all(|r| r.role == "tool"), "no user prose row");
        let rows = project_trace_entries(vec![e], &HashMap::new());
        assert!(rows.iter().all(|r| r.kind != "user"), "no user trace row");
    }
}
