//! Line-level search presentation shared by scoped and global terminal search.
//! Machine event candidates remain compatible with protocol v1.
use std::sync::Arc;

use crate::model::{SearchCandidate, Transcript, TranscriptEvent, ViewMode, one_line};

const CONTEXT_LINES: usize = 3;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LineHit {
    pub line_index: usize,
    pub display: String,
    pub preview: Arc<TranscriptPreview>,
    /// One-based row in the complete preview, not a clipped excerpt.
    pub preview_line: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptPreview {
    pub lines: Vec<String>,
    pub event_body_starts: Vec<usize>,
}

impl TranscriptPreview {
    fn build(transcript: &Transcript, mode: ViewMode) -> Self {
        let session = &transcript.session;
        let mut lines = vec![
            plain_line(&session.title()),
            plain_line(&session.workspace),
            format!(
                "{} · {} · {}",
                session.backend,
                session.id,
                session.timestamp_label()
            ),
            String::new(),
        ];
        let mut event_body_starts = Vec::new();
        for (index, event) in transcript.visible_events(mode).enumerate() {
            let title = event
                .title
                .as_deref()
                .map(|title| format!(" · {}", plain_line(title)))
                .unwrap_or_default();
            lines.push(format!(
                "── {}{title} · message {} ──",
                event.kind.label(),
                index + 1
            ));
            event_body_starts.push(lines.len() + 1);
            for (line_index, text) in event.displayed_text(mode).lines().enumerate() {
                lines.push(format!("{:>5}  {}", line_index + 1, plain_line(text)));
            }
            lines.push(String::new());
        }
        Self {
            lines,
            event_body_starts,
        }
    }
}

/// Do not allow saved chat content to inject terminal escapes or picker fields.
pub fn plain_line(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

fn display_path(path: &str) -> String {
    let path = plain_line(path);
    let length = path.chars().count();
    if length > 32 {
        format!("…{}", path.chars().skip(length - 31).collect::<String>())
    } else {
        path
    }
}

fn clipped_line(text: &str) -> String {
    let text = plain_line(text);
    if text.chars().count() > 240 {
        format!("{}…", text.chars().take(239).collect::<String>())
    } else {
        text
    }
}

fn excerpt(event: &TranscriptEvent, mode: ViewMode, tail: bool) -> Vec<String> {
    let lines: Vec<_> = event.displayed_text(mode).lines().collect();
    let start = if tail {
        lines.len().saturating_sub(CONTEXT_LINES)
    } else {
        0
    };
    let end = (start + CONTEXT_LINES).min(lines.len());
    let mut result = vec![format!("── {} ──", event.kind.label())];
    if start > 0 {
        result.push("  …".into());
    }
    result.extend(
        lines[start..end]
            .iter()
            .map(|line| format!("  {}", clipped_line(line))),
    );
    if end < lines.len() {
        result.push("  …".into());
    }
    result
}

pub fn event_candidates(transcript: &Transcript, mode: ViewMode) -> Vec<SearchCandidate> {
    let session = &transcript.session;
    let events: Vec<_> = transcript.visible_events(mode).collect();
    let preview = Arc::new(TranscriptPreview::build(transcript, mode));
    events
        .iter()
        .enumerate()
        .map(|(event_index, event)| SearchCandidate {
            preview: Arc::clone(&preview),
            backend: session.backend.clone(),
            session_id: session.id.clone(),
            session_title: session.title(),
            workspace: session.workspace.clone(),
            started: session.timestamp_label(),
            event_index,
            kind: event.kind,
            event_title: event.title.clone(),
            text: event.displayed_text(mode).to_owned(),
            context_before: event_index
                .checked_sub(1)
                .map(|index| excerpt(events[index], mode, true))
                .unwrap_or_default(),
            context_after: events
                .get(event_index + 1)
                .map(|event| excerpt(event, mode, false))
                .unwrap_or_default(),
        })
        .collect()
}

pub fn line_hits(candidate: &SearchCandidate) -> Vec<LineHit> {
    let lines: Vec<_> = candidate.text.lines().map(plain_line).collect();
    lines
        .iter()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(line_index, line)| {
            // Location comes first; keep the entire chat line searchable.
            let display = format!(
                "{} · {} · M{}:L{} │ {}",
                display_path(&candidate.workspace),
                one_line(&plain_line(&candidate.session_title), 32),
                candidate.event_index + 1,
                line_index + 1,
                line.trim(),
            );
            LineHit {
                line_index,
                display,
                preview: Arc::clone(&candidate.preview),
                preview_line: candidate.preview.event_body_starts[candidate.event_index]
                    + line_index,
            }
        })
        .collect()
}
