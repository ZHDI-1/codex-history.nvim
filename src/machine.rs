use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::{
    model::{EventKind, SessionSummary, Transcript, ViewMode, Workspace},
    store::{self, CodexSource, ScanResult},
};

pub const PROTOCOL_VERSION: u8 = 1;

pub fn catalog(source: &CodexSource) -> Result<Value> {
    let scan = store::scan(source)?;
    Ok(catalog_value(source, &scan))
}

pub fn transcript(source: &CodexSource, session_id: &str, mode: ViewMode) -> Result<Value> {
    let scan = store::scan(source)?;
    let session = find_session(&scan.workspaces, session_id)
        .with_context(|| format!("session not found: {session_id}"))?;
    let transcript = store::load_transcript(session)?;
    Ok(transcript_value(&transcript, mode))
}

pub fn search(source: &CodexSource, mode: ViewMode) -> Result<Value> {
    let scan = store::scan(source)?;
    let (candidates, mut warnings) = store::global_search_candidates(&scan.workspaces, mode);
    warnings.extend(scan.warnings);
    Ok(json!({
        "protocol_version": PROTOCOL_VERSION,
        "mode": match mode {
            ViewMode::Full => "full",
            ViewMode::AnswersOnly => "answers",
        },
        "warnings": warnings,
        "candidates": candidates.iter().map(|candidate| json!({
            "session_id": candidate.session_id,
            "session_title": candidate.session_title,
            "workspace": candidate.workspace,
            "started": candidate.started,
            "event_index": candidate.event_index,
            "kind": event_kind(candidate.kind),
            "label": candidate.kind.label(),
            "title": candidate.event_title,
            "text": candidate.text,
        })).collect::<Vec<_>>(),
    }))
}

pub fn resolve_session(source: &CodexSource, session_id: &str) -> Result<SessionSummary> {
    let scan = store::scan(source)?;
    find_session(&scan.workspaces, session_id)
        .cloned()
        .with_context(|| format!("session not found: {session_id}"))
}

pub fn catalog_value(source: &CodexSource, scan: &ScanResult) -> Value {
    json!({
        "protocol_version": PROTOCOL_VERSION,
        "codex_home": source.home,
        "warnings": scan.warnings,
        "workspaces": scan.workspaces.iter().map(workspace_value).collect::<Vec<_>>(),
    })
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
        "mode": match mode {
            ViewMode::Full => "full",
            ViewMode::AnswersOnly => "answers",
        },
        "session": session_value(&transcript.session),
        "malformed_lines": transcript.malformed_lines,
        "answer_count": transcript.answer_count(),
        "turn_count": transcript.turns.len(),
        "diagnostics": {
            "indexed_prompt_count": transcript.diagnostics.indexed_prompt_count,
            "rollout_user_message_count": transcript.diagnostics.rollout_user_message_count,
            "duplicate_indexed_prompts": transcript.diagnostics.duplicate_indexed_prompts,
            "recovered_indexed_prompts": transcript.diagnostics.recovered_indexed_prompts,
            "aborted_turns": transcript.diagnostics.aborted_turns,
            "rolled_back_turns": transcript.diagnostics.rolled_back_turns,
            "compacted_windows": transcript.diagnostics.compacted_windows,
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
        "source": session.source,
        "cli_version": session.cli_version,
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

fn event_kind(kind: EventKind) -> &'static str {
    match kind {
        EventKind::User => "user",
        EventKind::Developer => "developer",
        EventKind::Answer => "answer",
        EventKind::Commentary => "commentary",
        EventKind::Reasoning => "reasoning",
        EventKind::ToolCall => "tool_call",
        EventKind::ToolResult => "tool_result",
        EventKind::System => "system",
    }
}
