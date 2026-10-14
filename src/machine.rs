use anyhow::{Context, Result};
use serde_json::{Map, Value, json};

use crate::{
    backend::{BackendDescriptor, HistoryBackend},
    model::{EventKind, SessionSummary, Transcript, ViewMode, Workspace},
    store::{self, ScanResult},
};

pub const PROTOCOL_VERSION: u8 = 1;

pub fn backends(descriptors: &[BackendDescriptor]) -> Value {
    json!({
        "protocol_version": PROTOCOL_VERSION,
        "backends": descriptors.iter().map(|descriptor| json!({
            "id": descriptor.id,
            "label": descriptor.label,
            "description": descriptor.description,
        })).collect::<Vec<_>>(),
    })
}

pub fn catalog(backend: &dyn HistoryBackend) -> Result<Value> {
    let scan = backend.scan()?;
    Ok(catalog_value(backend, &scan))
}

pub fn transcript(backend: &dyn HistoryBackend, session_id: &str, mode: ViewMode) -> Result<Value> {
    let scan = backend.scan()?;
    let session = find_session(&scan.workspaces, session_id)
        .with_context(|| format!("session not found: {session_id}"))?;
    let transcript = backend.load_transcript(session)?;
    Ok(transcript_value(&transcript, mode))
}

pub fn search(backend: &dyn HistoryBackend, mode: ViewMode) -> Result<Value> {
    let scan = backend.scan()?;
    let metadata = backend.metadata();
    let (candidates, mut warnings) =
        store::global_search_candidates(backend, &scan.workspaces, mode);
    warnings.extend(scan.warnings);
    Ok(json!({
        "protocol_version": PROTOCOL_VERSION,
        "backend": metadata.descriptor.id,
        "backend_label": metadata.descriptor.label,
        "mode": mode_name(mode),
        "warnings": warnings,
        "candidates": candidates.iter().map(|candidate| json!({
            "backend": candidate.backend,
            "session_id": candidate.session_id,
            "session_title": candidate.session_title,
            "workspace": candidate.workspace,
            "started": candidate.started,
            "event_index": candidate.event_index,
            "kind": event_kind(candidate.kind),
            "label": candidate.kind.label(),
            "title": candidate.event_title,
            "text": candidate.text,
            "context_before": candidate.context_before,
            "context_after": candidate.context_after,
        })).collect::<Vec<_>>(),
    }))
}

pub fn resolve_session(backend: &dyn HistoryBackend, session_id: &str) -> Result<SessionSummary> {
    let scan = backend.scan()?;
    find_session(&scan.workspaces, session_id)
        .cloned()
        .with_context(|| format!("session not found: {session_id}"))
}

pub fn catalog_value(backend: &dyn HistoryBackend, scan: &ScanResult) -> Value {
    let metadata = backend.metadata();
    let mut object = Map::new();
    object.insert("protocol_version".to_owned(), json!(PROTOCOL_VERSION));
    object.insert("backend".to_owned(), json!(metadata.descriptor.id));
    object.insert("backend_label".to_owned(), json!(metadata.descriptor.label));
    object.insert("backend_root".to_owned(), json!(metadata.root));
    object.insert("backend_root_label".to_owned(), json!(metadata.root_label));
    for (key, path) in metadata.path_fields {
        object.insert(key.to_owned(), json!(path));
    }
    object.insert("warnings".to_owned(), json!(scan.warnings));
    object.insert(
        "workspaces".to_owned(),
        Value::Array(scan.workspaces.iter().map(workspace_value).collect()),
    );
    Value::Object(object)
}

pub fn transcript_value(transcript: &Transcript, mode: ViewMode) -> Value {
    let events = transcript
        .visible_events(mode)
        .map(|event| {
            json!({
                "kind": event_kind(event.kind),
                "label": event.kind.label(),
                "timestamp": event.timestamp,
                "title": event.title,
                "text": event.displayed_text(mode),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "protocol_version": PROTOCOL_VERSION,
        "backend": transcript.session.backend,
        "backend_label": transcript.session.backend_label,
        "mode": mode_name(mode),
        "session": session_value(&transcript.session),
        "malformed_lines": transcript.malformed_lines,
        "answer_count": transcript.answer_count(),
        "clean_answer_count": transcript.clean_answer_count(),
        "turn_count": transcript.turns.len(),
        "turns": transcript.turns.iter().map(|turn| json!({
            "turn_id": turn.turn_id,
            "outcome": turn.outcome.label(),
            "reply_kind": turn.reply_kind.label(),
            "reply_id": turn.reply_id,
            "hidden_replies": turn.hidden_replies,
            "status": turn.status,
        })).collect::<Vec<_>>(),
        "diagnostics": {
            "indexed_prompt_count": transcript.diagnostics.indexed_prompt_count,
            "rollout_user_message_count": transcript.diagnostics.rollout_user_message_count,
            "duplicate_indexed_prompts": transcript.diagnostics.duplicate_indexed_prompts,
            "recovered_indexed_prompts": transcript.diagnostics.recovered_indexed_prompts,
            "aborted_turns": transcript.diagnostics.aborted_turns,
            "rolled_back_turns": transcript.diagnostics.rolled_back_turns,
            "compacted_windows": transcript.diagnostics.compacted_windows,
            "corrupt_ancestry": transcript.diagnostics.corrupt_ancestry,
        },
        "events": events,
    })
}

fn workspace_value(workspace: &Workspace) -> Value {
    json!({
        "path": workspace.path,
        "name": workspace.name(),
        "updated": workspace.updated_label(),
        "updated_at_ms": workspace.updated_at_ms,
        "prompt_count": workspace.prompt_count(),
        "sessions": workspace.sessions.iter().map(session_value).collect::<Vec<_>>(),
    })
}

fn session_value(session: &SessionSummary) -> Value {
    json!({
        "id": session.id,
        "title": session.title(),
        "workspace": session.workspace,
        "started": session.timestamp_label(),
        "created_at_ms": session.created_at_ms,
        "backend": session.backend,
        "backend_label": session.backend_label,
        "name": session.name,
        "source": session.source,
        "cli_version": session.cli_version,
        "schema_version": session.schema_version,
        "agent_path": session.agent_path,
        "archived": session.archived,
        "size_bytes": session.size_bytes,
        "prompt_count": session.prompts.len(),
    })
}

fn find_session<'a>(workspaces: &'a [Workspace], session_id: &str) -> Option<&'a SessionSummary> {
    workspaces
        .iter()
        .flat_map(|workspace| &workspace.sessions)
        .find(|session| session.id == session_id)
}

fn mode_name(mode: ViewMode) -> &'static str {
    match mode {
        ViewMode::Full => "full",
        ViewMode::AnswersOnly => "answers",
    }
}

fn event_kind(kind: EventKind) -> &'static str {
    match kind {
        EventKind::User => "user",
        EventKind::Developer => "developer",
        EventKind::Custom => "custom",
        EventKind::Answer => "answer",
        EventKind::Commentary => "commentary",
        EventKind::Reasoning => "reasoning",
        EventKind::ToolCall => "tool_call",
        EventKind::ToolResult => "tool_result",
        EventKind::System => "system",
    }
}
