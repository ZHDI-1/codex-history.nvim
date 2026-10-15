use std::path::PathBuf;

use chrono::{DateTime, Local, Utc};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexedPrompt {
    pub timestamp_secs: Option<i64>,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct SessionSummary {
    pub id: String,
    pub path: PathBuf,
    pub workspace: String,
    pub created_at_ms: i64,
    pub backend: String,
    pub backend_label: String,
    pub name: Option<String>,
    pub source: String,
    /// CLI version recorded by Codex or Claude Code. Retained for JSON v1 compatibility.
    pub cli_version: Option<String>,
    /// Backend storage schema version (for example, the Pi session version).
    pub schema_version: Option<u64>,
    pub agent_path: Option<String>,
    pub archived: bool,
    pub size_bytes: u64,
    pub prompts: Vec<IndexedPrompt>,
}

impl SessionSummary {
    pub fn title(&self) -> String {
        self.name
            .as_deref()
            .map(|name| one_line(name, 84))
            .filter(|title| !title.is_empty())
            .or_else(|| {
                self.prompts
                    .first()
                    .map(|prompt| one_line(&prompt.text, 84))
                    .filter(|title| !title.is_empty())
            })
            .or_else(|| {
                self.agent_path
                    .as_deref()
                    .map(|path| format!("Subagent · {path}"))
            })
            .unwrap_or_else(|| "Untitled session".to_owned())
    }

    pub fn short_id(&self) -> &str {
        self.id.get(..8).unwrap_or(&self.id)
    }

    pub fn timestamp_label(&self) -> String {
        DateTime::<Utc>::from_timestamp_millis(self.created_at_ms)
            .map(|time| {
                time.with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_else(|| "unknown time".to_owned())
    }
}

#[derive(Clone, Debug)]
pub struct Workspace {
    pub path: String,
    pub sessions: Vec<SessionSummary>,
    pub updated_at_ms: i64,
}

impl Workspace {
    pub fn name(&self) -> String {
        if self.path == "(unknown workspace)" {
            return self.path.clone();
        }

        PathBuf::from(&self.path)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.path)
            .to_owned()
    }

    pub fn updated_label(&self) -> String {
        DateTime::<Utc>::from_timestamp_millis(self.updated_at_ms)
            .map(|time| {
                time.with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_else(|| "unknown time".to_owned())
    }

    pub fn prompt_count(&self) -> usize {
        self.sessions
            .iter()
            .map(|session| session.prompts.len())
            .sum()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventKind {
    User,
    Developer,
    Custom,
    Answer,
    Commentary,
    Reasoning,
    ToolCall,
    ToolResult,
    System,
}

impl EventKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::User => "USER",
            Self::Developer => "DEVELOPER",
            Self::Custom => "CUSTOM CONTEXT",
            Self::Answer => "FINAL ANSWER",
            Self::Commentary => "ASSISTANT · PROGRESS",
            Self::Reasoning => "REASONING",
            Self::ToolCall => "TOOL CALL",
            Self::ToolResult => "TOOL RESULT",
            Self::System => "SYSTEM",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TranscriptEvent {
    pub sequence: usize,
    pub timestamp: Option<String>,
    pub turn_id: Option<String>,
    pub kind: EventKind,
    pub title: Option<String>,
    pub text: String,
    pub clean_text: Option<String>,
}

impl TranscriptEvent {
    pub fn displayed_text(&self, _mode: ViewMode) -> &str {
        &self.text
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TurnOutcome {
    Completed,
    Waiting,
    Incomplete,
    Aborted,
    Error,
    Truncated,
    RolledBack,
    InProgress,
    #[default]
    Unknown,
}

impl TurnOutcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Waiting => "waiting",
            Self::Incomplete => "incomplete",
            Self::Aborted => "aborted",
            Self::Error => "error",
            Self::Truncated => "truncated",
            Self::RolledBack => "rolled_back",
            Self::InProgress => "in_progress",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ReplyKind {
    Completed,
    Partial,
    Previous,
    #[default]
    None,
}

impl ReplyKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Partial => "partial",
            Self::Previous => "previous",
            Self::None => "none",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConversationTurn {
    pub turn_id: Option<String>,
    pub sequence: usize,
    pub prompts: Vec<TranscriptEvent>,
    pub final_answers: Vec<TranscriptEvent>,
    pub partial_output: Option<TranscriptEvent>,
    pub outcome: TurnOutcome,
    pub status: Option<String>,
    pub reply_kind: ReplyKind,
    pub reply_id: Option<String>,
    pub hidden_replies: usize,
}

#[derive(Clone, Debug, Default)]
pub struct TranscriptDiagnostics {
    pub indexed_prompt_count: usize,
    pub rollout_user_message_count: usize,
    pub duplicate_indexed_prompts: usize,
    pub recovered_indexed_prompts: usize,
    pub aborted_turns: usize,
    pub rolled_back_turns: usize,
    pub compacted_windows: usize,
    pub corrupt_ancestry: usize,
}

#[derive(Clone, Debug)]
pub struct SearchCandidate {
    /// Shared once per session; never duplicated for each line hit or sent in JSON.
    pub preview: std::sync::Arc<crate::search::TranscriptPreview>,
    pub backend: String,
    pub session_id: String,
    pub session_title: String,
    pub workspace: String,
    pub started: String,
    pub event_index: usize,
    pub kind: EventKind,
    pub event_title: Option<String>,
    pub text: String,
    /// Bounded excerpts from the adjacent visible messages, never hidden events.
    pub context_before: Vec<String>,
    pub context_after: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Transcript {
    pub session: SessionSummary,
    pub events: Vec<TranscriptEvent>,
    pub clean_events: Vec<TranscriptEvent>,
    pub turns: Vec<ConversationTurn>,
    pub diagnostics: TranscriptDiagnostics,
    pub malformed_lines: usize,
}

impl Transcript {
    pub fn visible_events(&self, mode: ViewMode) -> std::slice::Iter<'_, TranscriptEvent> {
        match mode {
            ViewMode::Full => self.events.iter(),
            ViewMode::AnswersOnly => self.clean_events.iter(),
        }
    }

    /// Stored full-transcript answers. This preserves the v1 Codex protocol metric.
    pub fn answer_count(&self) -> usize {
        self.events
            .iter()
            .filter(|event| event.kind == EventKind::Answer)
            .count()
    }

    /// Successful replies selected by the clean-turn projection.
    pub fn clean_answer_count(&self) -> usize {
        self.clean_events
            .iter()
            .filter(|event| event.kind == EventKind::Answer)
            .count()
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ViewMode {
    Full,
    #[default]
    AnswersOnly,
}

impl ViewMode {
    pub fn toggle(&mut self) {
        *self = match self {
            Self::Full => Self::AnswersOnly,
            Self::AnswersOnly => Self::Full,
        };
    }
}

#[derive(Clone, Debug)]
pub struct RenderedLine {
    pub text: String,
    pub kind: EventKind,
    pub header: bool,
    /// Zero-based visible event and original body line (shared by wrapped rows).
    pub source: Option<(usize, usize)>,
}

#[derive(Clone, Debug, Default)]
pub struct RenderedTranscript {
    pub width: usize,
    pub mode: ViewMode,
    pub lines: Vec<RenderedLine>,
}

impl RenderedTranscript {
    pub fn build(transcript: &Transcript, mode: ViewMode, width: usize) -> Self {
        let body_width = width.saturating_sub(4).max(12);
        let mut lines = Vec::new();

        for (event_index, event) in transcript.visible_events(mode).enumerate() {
            let time = event
                .timestamp
                .as_deref()
                .and_then(short_time)
                .map(|time| format!("{time}  "))
                .unwrap_or_default();
            let suffix = event
                .title
                .as_deref()
                .map(|title| format!("  ·  {title}"))
                .unwrap_or_default();
            lines.push(RenderedLine {
                text: format!("{time}{}{suffix}", event.kind.label()),
                kind: event.kind,
                header: true,
                source: None,
            });

            let text = event.displayed_text(mode);
            if text.is_empty() {
                lines.push(RenderedLine {
                    text: "  (empty)".to_owned(),
                    kind: event.kind,
                    header: false,
                    source: None,
                });
            } else {
                for (line_index, source_line) in text.lines().enumerate() {
                    if source_line.is_empty() {
                        lines.push(RenderedLine {
                            text: String::new(),
                            kind: event.kind,
                            header: false,
                            source: Some((event_index, line_index)),
                        });
                        continue;
                    }
                    for wrapped in textwrap::wrap(source_line, body_width) {
                        lines.push(RenderedLine {
                            text: format!("  {wrapped}"),
                            kind: event.kind,
                            header: false,
                            source: Some((event_index, line_index)),
                        });
                    }
                }
            }

            lines.push(RenderedLine {
                text: String::new(),
                kind: event.kind,
                header: false,
                source: None,
            });
        }

        if lines.last().is_some_and(|line| line.text.is_empty()) {
            lines.pop();
        }

        Self { width, mode, lines }
    }
}

pub fn one_line(input: &str, max_chars: usize) -> String {
    let normalized = input.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= max_chars {
        normalized
    } else {
        let mut output = normalized
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect::<String>();
        output.push('…');
        output
    }
}

fn short_time(timestamp: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(|time| time.with_timezone(&Local).format("%H:%M").to_string())
}

pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}
