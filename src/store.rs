use std::collections::BTreeMap;

use anyhow::Result;

use crate::{
    backend::HistoryBackend,
    model::{SearchCandidate, SessionSummary, Transcript, ViewMode, Workspace},
};

pub use crate::backends::codex::CodexSource;

#[derive(Debug, Default)]
pub struct ScanResult {
    pub workspaces: Vec<Workspace>,
    pub warnings: Vec<String>,
}

/// Group backend-produced summaries without embedding provider rules in callers.
pub fn group_sessions(sessions: Vec<SessionSummary>) -> Vec<Workspace> {
    let mut grouped: BTreeMap<String, Vec<SessionSummary>> = BTreeMap::new();
    for session in sessions {
        grouped
            .entry(session.workspace.clone())
            .or_default()
            .push(session);
    }

    let mut workspaces = grouped
        .into_iter()
        .map(|(path, mut sessions)| {
            sessions.sort_by(|left, right| right.created_at_ms.cmp(&left.created_at_ms));
            let updated_at_ms = sessions
                .first()
                .map(|session| session.created_at_ms)
                .unwrap_or_default();
            Workspace {
                path,
                sessions,
                updated_at_ms,
            }
        })
        .collect::<Vec<_>>();
    workspaces.sort_by(|left, right| right.updated_at_ms.cmp(&left.updated_at_ms));
    workspaces
}

pub fn global_search_candidates(
    backend: &dyn HistoryBackend,
    workspaces: &[Workspace],
    mode: ViewMode,
) -> (Vec<SearchCandidate>, Vec<String>) {
    let mut candidates = Vec::new();
    let mut warnings = Vec::new();
    for session in workspaces
        .iter()
        .flat_map(|workspace| workspace.sessions.iter())
    {
        let transcript = match backend.load_transcript(session) {
            Ok(transcript) => transcript,
            Err(error) => {
                warnings.push(format!("{}: {error:#}", session.path.display()));
                continue;
            }
        };
        for (event_index, event) in transcript.visible_events(mode).enumerate() {
            candidates.push(SearchCandidate {
                backend: session.backend.clone(),
                session_id: session.id.clone(),
                session_title: session.title(),
                workspace: session.workspace.clone(),
                started: session.timestamp_label(),
                event_index,
                kind: event.kind,
                event_title: event.title.clone(),
                text: event.displayed_text(mode).to_owned(),
            });
        }
    }
    (candidates, warnings)
}

// Legacy Codex wrappers keep the original Rust API discoverable. Generic code
// uses HistoryBackend directly.
pub fn scan(source: &CodexSource) -> Result<ScanResult> {
    crate::backends::codex::scan(source)
}

pub fn load_transcript(session: &SessionSummary) -> Result<Transcript> {
    crate::backends::codex::load_transcript(session)
}
