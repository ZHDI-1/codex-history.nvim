use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;
use walkdir::WalkDir;

use crate::{
    backend::{BackendMetadata, HistoryBackend, PI_BACKEND},
    model::{
        ConversationTurn, EventKind, IndexedPrompt, SessionSummary, Transcript,
        TranscriptDiagnostics, TranscriptEvent, TurnOutcome,
    },
    store::{self, ScanResult},
};

#[derive(Clone, Debug)]
pub struct PiSource {
    /// Pi's agent/config directory (not the sessions directory).
    pub home: PathBuf,
    /// Session scan root. Custom roots may be flat or recursive.
    pub sessions_dir: PathBuf,
}

impl PiSource {
    pub fn discover(
        override_home: Option<PathBuf>,
        override_sessions_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let home = override_home
            .or_else(|| std::env::var_os("PI_CODING_AGENT_DIR").map(PathBuf::from))
            .or_else(|| dirs::home_dir().map(|home| home.join(".pi/agent")))
            .context("could not determine the Pi agent directory; pass --pi-home")?;
        let sessions_dir = override_sessions_dir
            .or_else(|| std::env::var_os("PI_CODING_AGENT_SESSION_DIR").map(PathBuf::from))
            .unwrap_or_else(|| home.join("sessions"));
        Ok(Self { home, sessions_dir })
    }
}

impl HistoryBackend for PiSource {
    fn metadata(&self) -> BackendMetadata {
        BackendMetadata {
            descriptor: PI_BACKEND,
            root: self.sessions_dir.clone(),
            root_label: "Pi sessions directory",
            path_fields: [
                ("pi_home", self.home.clone()),
                ("pi_sessions_dir", self.sessions_dir.clone()),
            ]
            .into_iter()
            .collect(),
        }
    }

    fn scan(&self) -> Result<ScanResult> {
        scan(self)
    }

    fn load_transcript(&self, session: &SessionSummary) -> Result<Transcript> {
        load_transcript(session)
    }
}

#[derive(Clone, Debug)]
struct PiEntry {
    sequence: usize,
    id: String,
    parent_id: Option<String>,
    timestamp: Option<String>,
    value: Value,
}

#[derive(Debug)]
struct ParsedSession {
    id: String,
    cwd: String,
    header_timestamp: Option<String>,
    version: u64,
    parent_session: Option<String>,
    entries: Vec<PiEntry>,
    malformed_lines: usize,
    duplicate_ids: usize,
}

#[derive(Debug, Default)]
struct ActivePath {
    indices: Vec<usize>,
    corrupt_links: usize,
}

pub fn scan(source: &PiSource) -> Result<ScanResult> {
    let mut sessions = Vec::new();
    let mut warnings = Vec::new();

    if source.sessions_dir.exists() {
        for entry in WalkDir::new(&source.sessions_dir).follow_links(false) {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    warnings.push(format!("Pi session scan: {error}"));
                    continue;
                }
            };
            if !entry.file_type().is_file()
                || entry.path().extension().and_then(|extension| extension.to_str())
                    != Some("jsonl")
            {
                continue;
            }
            match read_summary(entry.path()) {
                Ok(summary) => sessions.push(summary),
                Err(error) => warnings.push(format!("{}: {error:#}", entry.path().display())),
            }
        }
    } else {
        warnings.push(format!(
            "Pi sessions directory does not exist: {}",
            source.sessions_dir.display()
        ));
    }

    Ok(ScanResult {
        workspaces: store::group_sessions(sessions),
        warnings,
    })
}

fn read_summary(path: &Path) -> Result<SessionSummary> {
    let metadata = std::fs::metadata(path).context("read Pi session metadata")?;
    let parsed = parse_file(path)?;
    let active = active_path(&parsed.entries);
    let mut prompts = Vec::new();
    for index in active.indices {
        let entry = &parsed.entries[index];
        if entry.value.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        let message = entry.value.get("message").unwrap_or(&Value::Null);
        if message.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let text = message
            .get("content")
            .map(content_text)
            .unwrap_or_default();
        if text.trim().is_empty() {
            continue;
        }
        prompts.push(IndexedPrompt {
            timestamp_secs: message_timestamp_ms(message)
                .map(|timestamp| timestamp.div_euclid(1_000)),
            text,
        });
    }

    let mut name = None;
    for entry in &parsed.entries {
        if entry.value.get("type").and_then(Value::as_str) == Some("session_info") {
            name = entry
                .value
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned);
        }
    }

    let created_at_ms = parsed
        .header_timestamp
        .as_deref()
        .and_then(parse_timestamp_ms)
        .or_else(|| {
            metadata
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|duration| duration.as_millis() as i64)
        })
        .unwrap_or_default();

    Ok(SessionSummary {
        id: parsed.id,
        path: path.to_path_buf(),
        workspace: if parsed.cwd.trim().is_empty() {
            "(unknown workspace)".to_owned()
        } else {
            parsed.cwd
        },
        created_at_ms,
        backend: PI_BACKEND.id.to_owned(),
        backend_label: PI_BACKEND.label.to_owned(),
        name,
        source: if parsed.parent_session.is_some() {
            "fork".to_owned()
        } else {
            "pi".to_owned()
        },
        cli_version: None,
        schema_version: Some(parsed.version),
        agent_path: None,
        archived: false,
        size_bytes: metadata.len(),
        prompts,
    })
}

pub fn load_transcript(session: &SessionSummary) -> Result<Transcript> {
    let parsed = parse_file(&session.path)?;
    let active = active_path(&parsed.entries);

    let mut events = Vec::new();
    let mut sequence = 0;
    for entry in &parsed.entries {
        append_full_events(entry, &mut sequence, &mut events);
    }

    let active_entries = active
        .indices
        .iter()
        .filter_map(|index| parsed.entries.get(*index))
        .collect::<Vec<_>>();
    let (turns, clean_events) = build_clean_conversation(&active_entries);
    let compacted_windows = parsed
        .entries
        .iter()
        .filter(|entry| {
            entry.value.get("type").and_then(Value::as_str) == Some("compaction")
        })
        .count();

    Ok(Transcript {
        session: session.clone(),
        events,
        clean_events,
        turns,
        diagnostics: TranscriptDiagnostics {
            compacted_windows,
            corrupt_ancestry: active.corrupt_links + parsed.duplicate_ids,
            ..TranscriptDiagnostics::default()
        },
        malformed_lines: parsed.malformed_lines,
    })
}

fn parse_file(path: &Path) -> Result<ParsedSession> {
    let file = File::open(path).with_context(|| format!("open Pi session {}", path.display()))?;
    let mut malformed_lines = 0;
    let mut values = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = match line {
            Ok(line) => line,
            Err(_) => {
                malformed_lines += 1;
                continue;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(&line) {
            Ok(value) => values.push(value),
            Err(_) => malformed_lines += 1,
        }
    }

    let header_index = values
        .iter()
        .position(|value| value.get("type").and_then(Value::as_str) == Some("session"))
        .context("missing Pi session header")?;
    if values[..header_index].iter().any(|value| !value.is_null()) {
        anyhow::bail!("Pi session header is not the first valid record")
    }
    let header = &values[header_index];
    let id = header
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .context("Pi session header has no id")?
        .to_owned();
    let cwd = header
        .get("cwd")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let version = header.get("version").and_then(Value::as_u64).unwrap_or(1);
    let header_timestamp = header
        .get("timestamp")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let parent_session = header
        .get("parentSession")
        .and_then(Value::as_str)
        .map(str::to_owned);

    let mut entries = Vec::new();
    let mut ids = HashSet::new();
    let mut duplicate_ids = 0;
    let mut previous_v1_id = None;
    for (source_sequence, value) in values.into_iter().skip(header_index + 1).enumerate() {
        if value.get("type").and_then(Value::as_str) == Some("session") {
            malformed_lines += 1;
            continue;
        }
        let (entry_id, parent_id) = if version < 2 {
            let id = format!("v1-{source_sequence:08x}");
            let parent = previous_v1_id.clone();
            previous_v1_id = Some(id.clone());
            (id, parent)
        } else {
            let Some(id) = value
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
            else {
                malformed_lines += 1;
                continue;
            };
            let parent = match value.get("parentId") {
                Some(Value::Null) => None,
                Some(Value::String(parent)) => Some(parent.clone()),
                _ => {
                    malformed_lines += 1;
                    continue;
                }
            };
            (id, parent)
        };
        if !ids.insert(entry_id.clone()) {
            duplicate_ids += 1;
            continue;
        }
        let timestamp = value
            .get("timestamp")
            .and_then(Value::as_str)
            .map(str::to_owned);
        entries.push(PiEntry {
            sequence: source_sequence,
            id: entry_id,
            parent_id,
            timestamp,
            value,
        });
    }

    Ok(ParsedSession {
        id,
        cwd,
        header_timestamp,
        version,
        parent_session,
        entries,
        malformed_lines,
        duplicate_ids,
    })
}

fn active_path(entries: &[PiEntry]) -> ActivePath {
    let Some(leaf) = entries.last() else {
        return ActivePath::default();
    };
    let by_id = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.id.as_str(), index))
        .collect::<HashMap<_, _>>();
    let mut path = Vec::new();
    let mut visited = HashSet::new();
    let mut current_id = Some(leaf.id.as_str());
    let mut corrupt_links = 0;

    while let Some(id) = current_id {
        if !visited.insert(id) {
            corrupt_links += 1;
            break;
        }
        let Some(index) = by_id.get(id).copied() else {
            corrupt_links += 1;
            break;
        };
        path.push(index);
        current_id = entries[index].parent_id.as_deref();
        if current_id.is_some_and(|parent| !by_id.contains_key(parent)) {
            corrupt_links += 1;
            break;
        }
    }
    path.reverse();
    ActivePath {
        indices: path,
        corrupt_links,
    }
}

fn append_full_events(entry: &PiEntry, sequence: &mut usize, events: &mut Vec<TranscriptEvent>) {
    let entry_type = entry.value.get("type").and_then(Value::as_str).unwrap_or("");
    match entry_type {
        "message" => append_message_events(entry, sequence, events),
        "model_change" => push_event(
            sequence,
            events,
            entry,
            EventKind::System,
            Some("Model changed".to_owned()),
            format!(
                "Pi selected {}/{}.",
                string_field(&entry.value, "provider").unwrap_or_else(|| "unknown".to_owned()),
                string_field(&entry.value, "modelId").unwrap_or_else(|| "unknown".to_owned())
            ),
        ),
        "thinking_level_change" => push_event(
            sequence,
            events,
            entry,
            EventKind::System,
            Some("Thinking level changed".to_owned()),
            format!(
                "Pi selected {} thinking.",
                string_field(&entry.value, "thinkingLevel")
                    .unwrap_or_else(|| "unknown".to_owned())
            ),
        ),
        "compaction" => push_event(
            sequence,
            events,
            entry,
            EventKind::System,
            Some("Context compacted".to_owned()),
            string_field(&entry.value, "summary").unwrap_or_else(|| {
                "Pi compacted earlier context; original active-branch entries remain in history."
                    .to_owned()
            }),
        ),
        "branch_summary" => push_event(
            sequence,
            events,
            entry,
            EventKind::System,
            Some("Branch summary".to_owned()),
            string_field(&entry.value, "summary").unwrap_or_default(),
        ),
        "custom_message" => push_event(
            sequence,
            events,
            entry,
            EventKind::Custom,
            custom_title(&entry.value, "Extension message"),
            entry
                .value
                .get("content")
                .map(content_text)
                .unwrap_or_default(),
        ),
        "custom" => push_event(
            sequence,
            events,
            entry,
            EventKind::Custom,
            custom_title(&entry.value, "Extension state"),
            entry
                .value
                .get("data")
                .map(value_text_without_images)
                .unwrap_or_default(),
        ),
        "session_info" => push_event(
            sequence,
            events,
            entry,
            EventKind::System,
            Some("Session name changed".to_owned()),
            string_field(&entry.value, "name")
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| "Session name cleared.".to_owned()),
        ),
        "label" => push_event(
            sequence,
            events,
            entry,
            EventKind::System,
            Some("Entry label changed".to_owned()),
            match string_field(&entry.value, "label") {
                Some(label) => format!("{}: {label}", string_field(&entry.value, "targetId").unwrap_or_default()),
                None => format!("Cleared label for {}.", string_field(&entry.value, "targetId").unwrap_or_default()),
            },
        ),
        _ => {}
    }
}

fn append_message_events(entry: &PiEntry, sequence: &mut usize, events: &mut Vec<TranscriptEvent>) {
    let message = entry.value.get("message").unwrap_or(&Value::Null);
    let role = message.get("role").and_then(Value::as_str).unwrap_or("");
    match role {
        "user" => push_event(
            sequence,
            events,
            entry,
            EventKind::User,
            None,
            message.get("content").map(content_text).unwrap_or_default(),
        ),
        "assistant" => {
            let stop_reason = message.get("stopReason").and_then(Value::as_str);
            let content = message.get("content").unwrap_or(&Value::Null);
            let mut emitted_text = false;
            match content {
                Value::Array(blocks) => {
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                emitted_text = true;
                                push_event(
                                    sequence,
                                    events,
                                    entry,
                                    if stop_reason == Some("stop") {
                                        EventKind::Answer
                                    } else {
                                        EventKind::Commentary
                                    },
                                    assistant_title(message),
                                    block
                                        .get("text")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_owned(),
                                );
                            }
                            Some("thinking") => push_event(
                                sequence,
                                events,
                                entry,
                                EventKind::Reasoning,
                                assistant_title(message),
                                block
                                    .get("thinking")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned(),
                            ),
                            Some("toolCall") => push_event(
                                sequence,
                                events,
                                entry,
                                EventKind::ToolCall,
                                block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                                block
                                    .get("arguments")
                                    .map(pretty_value)
                                    .unwrap_or_default(),
                            ),
                            Some(kind) if kind.contains("image") => push_event(
                                sequence,
                                events,
                                entry,
                                EventKind::Commentary,
                                assistant_title(message),
                                image_placeholder(block),
                            ),
                            _ => {}
                        }
                    }
                }
                Value::String(text) => {
                    emitted_text = true;
                    push_event(
                        sequence,
                        events,
                        entry,
                        if stop_reason == Some("stop") {
                            EventKind::Answer
                        } else {
                            EventKind::Commentary
                        },
                        assistant_title(message),
                        text.clone(),
                    );
                }
                _ => {}
            }
            if !emitted_text && stop_reason == Some("stop") {
                push_event(
                    sequence,
                    events,
                    entry,
                    EventKind::System,
                    Some("Assistant completed without text".to_owned()),
                    "Pi recorded a completed assistant response with no text block.".to_owned(),
                );
            }
            if let Some((title, text)) = assistant_terminal_status(message) {
                push_event(
                    sequence,
                    events,
                    entry,
                    EventKind::System,
                    Some(title),
                    text,
                );
            }
        }
        "toolResult" => {
            let title = format!(
                "{}{}",
                message
                    .get("toolName")
                    .and_then(Value::as_str)
                    .unwrap_or("tool"),
                if message.get("isError").and_then(Value::as_bool) == Some(true) {
                    " · error"
                } else {
                    ""
                }
            );
            push_event(
                sequence,
                events,
                entry,
                EventKind::ToolResult,
                Some(title),
                message.get("content").map(content_text).unwrap_or_default(),
            );
        }
        "bashExecution" => {
            let command = string_field(message, "command").unwrap_or_default();
            let mut output = string_field(message, "output").unwrap_or_default();
            let status = if message.get("cancelled").and_then(Value::as_bool) == Some(true) {
                "cancelled".to_owned()
            } else if let Some(code) = message.get("exitCode").and_then(Value::as_i64) {
                format!("exit {code}")
            } else {
                "no exit code".to_owned()
            };
            if message.get("truncated").and_then(Value::as_bool) == Some(true) {
                output.push_str("\n\n[output truncated by Pi]");
            }
            push_event(
                sequence,
                events,
                entry,
                EventKind::ToolResult,
                Some(format!("Bash · {status} · {}", one_line(&command, 72))),
                output,
            );
        }
        "custom" | "hookMessage" | "customMessage" => push_event(
            sequence,
            events,
            entry,
            EventKind::Custom,
            custom_title(message, "Extension message"),
            message.get("content").map(content_text).unwrap_or_default(),
        ),
        "branchSummary" => push_event(
            sequence,
            events,
            entry,
            EventKind::System,
            Some("Branch summary".to_owned()),
            string_field(message, "summary").unwrap_or_default(),
        ),
        "compactionSummary" => push_event(
            sequence,
            events,
            entry,
            EventKind::System,
            Some("Compaction summary".to_owned()),
            string_field(message, "summary").unwrap_or_default(),
        ),
        _ => {}
    }
}

fn build_clean_conversation(entries: &[&PiEntry]) -> (Vec<ConversationTurn>, Vec<TranscriptEvent>) {
    let mut turns = Vec::new();
    for entry in entries {
        if entry.value.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        let message = entry.value.get("message").unwrap_or(&Value::Null);
        match message.get("role").and_then(Value::as_str) {
            Some("user") => {
                finalize_open_turn(turns.last_mut());
                let text = message.get("content").map(content_text).unwrap_or_default();
                turns.push(ConversationTurn {
                    turn_id: Some(entry.id.clone()),
                    sequence: entry.sequence,
                    prompts: vec![TranscriptEvent {
                        sequence: entry.sequence,
                        timestamp: event_timestamp(entry, message),
                        turn_id: Some(entry.id.clone()),
                        kind: EventKind::User,
                        title: None,
                        text,
                        clean_text: None,
                    }],
                    final_answers: Vec::new(),
                    partial_output: None,
                    outcome: TurnOutcome::InProgress,
                    status: None,
                });
            }
            Some("assistant") => {
                let Some(turn) = turns.last_mut() else {
                    continue;
                };
                let text = assistant_text(message);
                let event = (!text.is_empty()).then(|| TranscriptEvent {
                    sequence: entry.sequence,
                    timestamp: event_timestamp(entry, message),
                    turn_id: turn.turn_id.clone(),
                    kind: if message.get("stopReason").and_then(Value::as_str) == Some("stop") {
                        EventKind::Answer
                    } else {
                        EventKind::Commentary
                    },
                    title: assistant_title(message),
                    text,
                    clean_text: None,
                });
                match message.get("stopReason").and_then(Value::as_str) {
                    Some("stop") => {
                        if let Some(event) = event {
                            turn.final_answers.push(event);
                        }
                        turn.outcome = TurnOutcome::Completed;
                        turn.status = if turn.final_answers.is_empty() {
                            Some("Pi completed this turn, but no final answer was recorded.".to_owned())
                        } else {
                            None
                        };
                    }
                    Some("aborted") => {
                        if let Some(event) = event {
                            turn.partial_output = Some(event);
                        }
                        turn.outcome = TurnOutcome::Aborted;
                        turn.status = Some(assistant_status_text(message, "aborted"));
                    }
                    Some("error") => {
                        if let Some(event) = event {
                            turn.partial_output = Some(event);
                        }
                        turn.outcome = TurnOutcome::Error;
                        turn.status = Some(assistant_status_text(message, "failed"));
                    }
                    Some("length") => {
                        if let Some(event) = event {
                            turn.partial_output = Some(event);
                        }
                        turn.outcome = TurnOutcome::Truncated;
                        turn.status = Some(assistant_status_text(message, "reached its output limit"));
                    }
                    Some("toolUse" | "pending" | "deferred") | None | Some(_) => {
                        if let Some(event) = event {
                            turn.partial_output = Some(event);
                        }
                        turn.outcome = TurnOutcome::InProgress;
                        turn.status = None;
                    }
                }
            }
            _ => {}
        }
    }
    finalize_open_turn(turns.last_mut());
    let clean_events = flatten_clean_turns(&turns);
    (turns, clean_events)
}

fn finalize_open_turn(turn: Option<&mut ConversationTurn>) {
    let Some(turn) = turn else {
        return;
    };
    if turn.outcome == TurnOutcome::InProgress && turn.status.is_none() {
        turn.status = Some("This Pi turn had no persisted final completion and remains in progress.".to_owned());
    }
}

fn flatten_clean_turns(turns: &[ConversationTurn]) -> Vec<TranscriptEvent> {
    let mut events = Vec::new();
    for turn in turns {
        events.extend(turn.prompts.iter().cloned());
        events.extend(turn.final_answers.iter().cloned());
        if turn.final_answers.is_empty() {
            if let Some(partial) = &turn.partial_output {
                let mut partial = partial.clone();
                partial.title = Some("Partial assistant output".to_owned());
                events.push(partial);
            }
        }
        if let Some(status) = &turn.status {
            events.push(TranscriptEvent {
                sequence: turn
                    .final_answers
                    .last()
                    .or(turn.partial_output.as_ref())
                    .map(|event| event.sequence.saturating_add(1))
                    .unwrap_or_else(|| turn.sequence.saturating_add(1)),
                timestamp: turn
                    .final_answers
                    .last()
                    .or(turn.partial_output.as_ref())
                    .and_then(|event| event.timestamp.clone()),
                turn_id: turn.turn_id.clone(),
                kind: EventKind::System,
                title: Some(match turn.outcome {
                    TurnOutcome::Completed => "No final answer",
                    TurnOutcome::Aborted => "Turn aborted",
                    TurnOutcome::Error => "Turn failed",
                    TurnOutcome::Truncated => "Turn truncated",
                    TurnOutcome::RolledBack => "Turn rolled back",
                    TurnOutcome::InProgress | TurnOutcome::Unknown => "Turn in progress",
                }
                .to_owned()),
                text: status.clone(),
                clean_text: None,
            });
        }
    }
    events
}

fn push_event(
    sequence: &mut usize,
    events: &mut Vec<TranscriptEvent>,
    entry: &PiEntry,
    kind: EventKind,
    title: Option<String>,
    text: String,
) {
    events.push(TranscriptEvent {
        sequence: *sequence,
        timestamp: event_timestamp(entry, entry.value.get("message").unwrap_or(&Value::Null)),
        turn_id: Some(entry.id.clone()),
        kind,
        title,
        text,
        clean_text: None,
    });
    *sequence += 1;
}

fn assistant_text(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

fn assistant_title(message: &Value) -> Option<String> {
    let provider = message.get("provider").and_then(Value::as_str);
    let model = message.get("model").and_then(Value::as_str);
    match (provider, model) {
        (Some(provider), Some(model)) => Some(format!("{provider}/{model}")),
        (_, Some(model)) => Some(model.to_owned()),
        _ => None,
    }
}

fn assistant_terminal_status(message: &Value) -> Option<(String, String)> {
    match message.get("stopReason").and_then(Value::as_str) {
        Some("aborted") => Some((
            "Assistant aborted".to_owned(),
            assistant_status_text(message, "aborted"),
        )),
        Some("error") => Some((
            "Assistant error".to_owned(),
            assistant_status_text(message, "failed"),
        )),
        Some("length") => Some((
            "Assistant output truncated".to_owned(),
            assistant_status_text(message, "reached its output limit"),
        )),
        _ => None,
    }
}

fn assistant_status_text(message: &Value, state: &str) -> String {
    let detail = message
        .get("errorMessage")
        .and_then(Value::as_str)
        .filter(|detail| !detail.trim().is_empty());
    match detail {
        Some(detail) => format!("Pi {state}: {detail}"),
        None => format!("Pi {state}; no additional detail was recorded."),
    }
}

fn event_timestamp(entry: &PiEntry, message: &Value) -> Option<String> {
    entry.timestamp.clone().or_else(|| {
        message_timestamp_ms(message).and_then(|timestamp| {
            DateTime::<Utc>::from_timestamp_millis(timestamp)
                .map(|time| time.to_rfc3339_opts(SecondsFormat::Millis, true))
        })
    })
}

fn message_timestamp_ms(message: &Value) -> Option<i64> {
    message.get("timestamp").and_then(Value::as_i64)
}

fn parse_timestamp_ms(timestamp: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(|time| time.timestamp_millis())
}

fn content_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| match block.get("type").and_then(Value::as_str) {
                Some("text") => block.get("text").and_then(Value::as_str).map(str::to_owned),
                Some(kind) if kind.contains("image") => Some(image_placeholder(block)),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        Value::Null => String::new(),
        other => pretty_value(other),
    }
}

fn image_placeholder(block: &Value) -> String {
    block
        .get("mimeType")
        .and_then(Value::as_str)
        .map(|mime| format!("[image: {mime}]"))
        .unwrap_or_else(|| "[image]".to_owned())
}

fn value_text_without_images(value: &Value) -> String {
    let mut value = value.clone();
    redact_image_data(&mut value);
    pretty_value(&value)
}

fn redact_image_data(value: &mut Value) {
    match value {
        Value::Array(items) => {
            for item in items {
                redact_image_data(item);
            }
        }
        Value::Object(object) => {
            if object
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind.contains("image"))
            {
                object.remove("data");
                object.insert("placeholder".to_owned(), Value::String("[image]".to_owned()));
            } else {
                for item in object.values_mut() {
                    redact_image_data(item);
                }
            }
        }
        _ => {}
    }
}

fn pretty_value(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

fn custom_title(value: &Value, fallback: &str) -> Option<String> {
    Some(
        value
            .get("customType")
            .and_then(Value::as_str)
            .filter(|custom_type| !custom_type.is_empty())
            .map(|custom_type| format!("{fallback} · {custom_type}"))
            .unwrap_or_else(|| fallback.to_owned()),
    )
}

fn string_field(value: &Value, field: &str) -> Option<String> {
    value.get(field).and_then(Value::as_str).map(str::to_owned)
}

fn one_line(value: &str, max_chars: usize) -> String {
    crate::model::one_line(value, max_chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycle_detection_terminates() {
        let entry = |id: &str, parent: Option<&str>, sequence| PiEntry {
            sequence,
            id: id.to_owned(),
            parent_id: parent.map(str::to_owned),
            timestamp: None,
            value: serde_json::json!({"type":"custom"}),
        };
        let entries = vec![entry("a", Some("b"), 0), entry("b", Some("a"), 1)];
        let path = active_path(&entries);
        assert_eq!(path.corrupt_links, 1);
        assert_eq!(path.indices.len(), 2);
    }

    #[test]
    fn content_images_are_placeholders() {
        let text = content_text(&serde_json::json!([
            {"type":"text", "text":"hello"},
            {"type":"image", "mimeType":"image/png", "data":"private-base64"}
        ]));
        assert_eq!(text, "hello\n\n[image: image/png]");
        assert!(!text.contains("private-base64"));
    }
}
