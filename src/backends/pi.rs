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
        ConversationTurn, EventKind, IndexedPrompt, ReplyKind, SessionSummary, Transcript,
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
                || entry
                    .path()
                    .extension()
                    .and_then(|extension| extension.to_str())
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
        let text = prompt_text(message);
        prompts.push(IndexedPrompt {
            timestamp_secs: message_timestamp_ms(message)
                .map(|timestamp| timestamp.div_euclid(1_000)),
            text,
        });
    }

    let mut name = None;
    for entry in &parsed.entries {
        if entry.value.get("type").and_then(Value::as_str) == Some("session_info") {
            // Pi resolves the latest persisted session_info entry globally, even
            // when that entry clears a name or sits outside the active branch.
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
    let compacted_windows = active_entries
        .iter()
        .filter(|entry| entry.value.get("type").and_then(Value::as_str) == Some("compaction"))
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
    let entry_type = entry
        .value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("");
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
                string_field(&entry.value, "thinkingLevel").unwrap_or_else(|| "unknown".to_owned())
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
                Some(label) => format!(
                    "{}: {label}",
                    string_field(&entry.value, "targetId").unwrap_or_default()
                ),
                None => format!(
                    "Cleared label for {}.",
                    string_field(&entry.value, "targetId").unwrap_or_default()
                ),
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
            prompt_text(message),
        ),
        "assistant" => {
            let content = message.get("content").unwrap_or(&Value::Null);
            let has_tools = assistant_has_tools(message);
            let normally_complete = assistant_completed_normally(message) && !has_tools;
            let mut emitted_text = false;
            match content {
                Value::Array(blocks) => {
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                emitted_text = true;
                                let kind = match text_phase(block) {
                                    Some(TextPhase::Commentary) => EventKind::Commentary,
                                    Some(TextPhase::FinalAnswer) => EventKind::Answer,
                                    None if normally_complete => EventKind::Answer,
                                    None => EventKind::Commentary,
                                };
                                push_event(
                                    sequence,
                                    events,
                                    entry,
                                    kind,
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
                                block.get("name").and_then(Value::as_str).map(str::to_owned),
                                block.get("arguments").map(pretty_value).unwrap_or_default(),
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
                        if normally_complete {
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
            if !emitted_text && assistant_completed_normally(message) {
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TextPhase {
    Commentary,
    FinalAnswer,
}

#[derive(Clone, Debug)]
struct CleanReply {
    id: String,
    event: TranscriptEvent,
}

#[derive(Clone, Debug)]
struct AssistantRecord {
    id: String,
    sequence: usize,
    timestamp: Option<String>,
    event: Option<TranscriptEvent>,
    stop_reason: AssistantStop,
    has_tools: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AssistantStop {
    Stop,
    LegacyAbsent,
    Aborted,
    Error,
    Length,
    Other,
}

#[derive(Clone, Debug)]
struct PendingTurn {
    id: String,
    sequence: usize,
    prompt: TranscriptEvent,
    last_assistant: Option<AssistantRecord>,
    completed: Option<CleanReply>,
    last_text: Option<CleanReply>,
    text_replies: usize,
}

fn build_clean_conversation(entries: &[&PiEntry]) -> (Vec<ConversationTurn>, Vec<TranscriptEvent>) {
    let mut turns = Vec::new();
    let mut clean_events = Vec::new();
    let mut current: Option<PendingTurn> = None;

    for entry in entries {
        if entry.value.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        let message = entry.value.get("message").unwrap_or(&Value::Null);
        match message.get("role").and_then(Value::as_str) {
            Some("user") => {
                if let Some(turn) = current.take() {
                    append_clean_turn(turn, &mut turns, &mut clean_events);
                }
                let id = entry.id.clone();
                current = Some(PendingTurn {
                    id: id.clone(),
                    sequence: entry.sequence,
                    prompt: TranscriptEvent {
                        sequence: entry.sequence,
                        timestamp: event_timestamp(entry, message),
                        turn_id: Some(id.clone()),
                        kind: EventKind::User,
                        title: None,
                        text: prompt_text(message),
                        clean_text: None,
                    },
                    last_assistant: None,
                    completed: None,
                    last_text: None,
                    text_replies: 0,
                });
            }
            Some("assistant") => {
                let Some(turn) = current.as_mut() else {
                    // Persisted assistants before the first user are orphans.
                    continue;
                };
                let all_text = assistant_text(message, true);
                let clean_text = assistant_text(message, false);
                let has_tools = assistant_has_tools(message);
                let stop_reason = assistant_stop(message);
                let base_event = |text: String, kind| TranscriptEvent {
                    sequence: entry.sequence,
                    timestamp: event_timestamp(entry, message),
                    turn_id: Some(turn.id.clone()),
                    kind,
                    title: assistant_title(message),
                    text,
                    clean_text: None,
                };

                let any_reply = (!all_text.is_empty()).then(|| CleanReply {
                    id: entry.id.clone(),
                    event: base_event(all_text, EventKind::Commentary),
                });
                if let Some(reply) = &any_reply {
                    turn.last_text = Some(reply.clone());
                    turn.text_replies += 1;
                }
                if !clean_text.is_empty()
                    && matches!(
                        stop_reason,
                        AssistantStop::Stop | AssistantStop::LegacyAbsent
                    )
                    && !has_tools
                {
                    turn.completed = Some(CleanReply {
                        id: entry.id.clone(),
                        event: base_event(clean_text, EventKind::Answer),
                    });
                }
                turn.last_assistant = Some(AssistantRecord {
                    id: entry.id.clone(),
                    sequence: entry.sequence,
                    timestamp: event_timestamp(entry, message),
                    event: any_reply.map(|reply| reply.event),
                    stop_reason,
                    has_tools,
                });
            }
            // Tool results and Pi's custom/summary/settings messages neither
            // start nor close a chronological user group.
            _ => {}
        }
    }
    if let Some(turn) = current {
        append_clean_turn(turn, &mut turns, &mut clean_events);
    }
    (turns, clean_events)
}

fn finish_clean_turn(turn: PendingTurn) -> ConversationTurn {
    let mut result = ConversationTurn {
        turn_id: Some(turn.id),
        sequence: turn.sequence,
        prompts: vec![turn.prompt],
        final_answers: Vec::new(),
        partial_output: None,
        outcome: TurnOutcome::Waiting,
        status: Some("No assistant reply recorded.".to_owned()),
        reply_kind: ReplyKind::None,
        reply_id: None,
        hidden_replies: 0,
    };
    let Some(last) = turn.last_assistant else {
        return result;
    };

    result.outcome = match last.stop_reason {
        AssistantStop::Error => TurnOutcome::Error,
        AssistantStop::Aborted => TurnOutcome::Aborted,
        AssistantStop::Length => TurnOutcome::Truncated,
        _ => TurnOutcome::Incomplete,
    };
    result.status = Some(
        match result.outcome {
            TurnOutcome::Error => "Latest response failed.",
            TurnOutcome::Aborted => "Latest response was interrupted.",
            TurnOutcome::Truncated => "Latest response was truncated.",
            _ => "No completed reply at this point.",
        }
        .to_owned(),
    );

    let failed = matches!(
        last.stop_reason,
        AssistantStop::Error | AssistantStop::Aborted | AssistantStop::Length
    );
    let selected = if failed {
        if let Some(event) = last.event {
            result.reply_kind = ReplyKind::Partial;
            Some(CleanReply { id: last.id, event })
        } else {
            let selected = turn.completed.or(turn.last_text);
            if selected.is_some() {
                result.reply_kind = ReplyKind::Previous;
            }
            selected
        }
    } else if !last.has_tools
        && turn
            .completed
            .as_ref()
            .is_some_and(|completed| completed.id == last.id)
    {
        result.outcome = TurnOutcome::Completed;
        result.status = None;
        result.reply_kind = ReplyKind::Completed;
        turn.completed
    } else {
        let has_completed = turn.completed.is_some();
        let selected = turn.completed.or(turn.last_text);
        if selected.is_some() {
            result.reply_kind = if has_completed {
                ReplyKind::Previous
            } else {
                ReplyKind::Partial
            };
        }
        selected
    };

    if let Some(mut selected) = selected {
        result.reply_id = Some(selected.id.clone());
        match result.reply_kind {
            ReplyKind::Completed => result.final_answers.push(selected.event),
            ReplyKind::Partial => {
                selected.event.kind = EventKind::Commentary;
                selected.event.title = reply_title("Partial assistant reply", selected.event.title);
                result.partial_output = Some(selected.event);
            }
            ReplyKind::Previous => {
                // An earlier clean completion must never look like the latest
                // assistant succeeded. It remains readable with an explicit label.
                selected.event.kind = EventKind::Commentary;
                selected.event.title = reply_title("Earlier assistant reply", selected.event.title);
                result.partial_output = Some(selected.event);
            }
            ReplyKind::None => {}
        }
    }
    result.hidden_replies = turn
        .text_replies
        .saturating_sub(usize::from(result.reply_kind != ReplyKind::None));
    result
}

fn append_clean_turn(
    pending: PendingTurn,
    turns: &mut Vec<ConversationTurn>,
    events: &mut Vec<TranscriptEvent>,
) {
    // Status describes the latest attempt, even when the selected reply is older
    // or that attempt contains no text. Waiting is anchored to the user prompt.
    let (sequence, timestamp) = pending
        .last_assistant
        .as_ref()
        .map(|last| (last.sequence, last.timestamp.clone()))
        .unwrap_or_else(|| (pending.prompt.sequence, pending.prompt.timestamp.clone()));
    let turn = finish_clean_turn(pending);
    events.extend(turn.prompts.iter().cloned());
    events.extend(turn.final_answers.iter().cloned());
    if let Some(partial) = &turn.partial_output {
        events.push(partial.clone());
    }
    if let Some(status) = &turn.status {
        events.push(TranscriptEvent {
            sequence,
            timestamp,
            turn_id: turn.turn_id.clone(),
            kind: EventKind::System,
            title: Some(
                match turn.outcome {
                    TurnOutcome::Waiting => "Waiting for assistant",
                    TurnOutcome::Incomplete | TurnOutcome::InProgress => "Turn incomplete",
                    TurnOutcome::Aborted => "Turn interrupted",
                    TurnOutcome::Error => "Turn failed",
                    TurnOutcome::Truncated => "Turn truncated",
                    TurnOutcome::RolledBack => "Turn rolled back",
                    TurnOutcome::Completed => "Completed",
                    TurnOutcome::Unknown => "Turn status unknown",
                }
                .to_owned(),
            ),
            text: status.clone(),
            clean_text: None,
        });
    }
    turns.push(turn);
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

fn assistant_text(message: &Value, include_commentary: bool) -> String {
    match message.get("content") {
        Some(Value::String(text)) if !text.trim().is_empty() => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter(|block| include_commentary || text_phase(block) != Some(TextPhase::Commentary))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

fn text_phase(block: &Value) -> Option<TextPhase> {
    let signature = block.get("textSignature")?.as_str()?;
    if !signature.starts_with('{') {
        return None;
    }
    let signature: Value = serde_json::from_str(signature).ok()?;
    if signature.get("v").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    match signature.get("phase").and_then(Value::as_str) {
        Some("commentary") => Some(TextPhase::Commentary),
        Some("final_answer") => Some(TextPhase::FinalAnswer),
        _ => None,
    }
}

fn assistant_has_tools(message: &Value) -> bool {
    message
        .get("content")
        .and_then(Value::as_array)
        .is_some_and(|blocks| {
            blocks
                .iter()
                .any(|block| block.get("type").and_then(Value::as_str) == Some("toolCall"))
        })
}

fn assistant_stop(message: &Value) -> AssistantStop {
    match message.get("stopReason") {
        None => AssistantStop::LegacyAbsent,
        Some(Value::String(reason)) => match reason.as_str() {
            "stop" => AssistantStop::Stop,
            "aborted" => AssistantStop::Aborted,
            "error" => AssistantStop::Error,
            "length" => AssistantStop::Length,
            _ => AssistantStop::Other,
        },
        _ => AssistantStop::Other,
    }
}

fn assistant_completed_normally(message: &Value) -> bool {
    matches!(
        assistant_stop(message),
        AssistantStop::Stop | AssistantStop::LegacyAbsent
    )
}

fn reply_title(prefix: &str, original: Option<String>) -> Option<String> {
    Some(match original {
        Some(original) => format!("{prefix} · {original}"),
        None => prefix.to_owned(),
    })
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

fn prompt_text(message: &Value) -> String {
    let content = message.get("content").unwrap_or(&Value::Null);
    match content {
        Value::String(text) => {
            if text.is_empty() {
                "[Empty user message]".to_owned()
            } else {
                text.clone()
            }
        }
        Value::Array(blocks) => {
            let text = blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n\n");
            let images = blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("image"))
                .count();
            let attachment = (images > 0).then(|| {
                format!(
                    "[{images} image{} attached]",
                    if images == 1 { "" } else { "s" }
                )
            });
            let prompt = [(!text.is_empty()).then_some(text), attachment]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("\n\n");
            if prompt.is_empty() {
                "[Empty user message]".to_owned()
            } else {
                prompt
            }
        }
        _ => "[Empty user message]".to_owned(),
    }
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
                object.insert(
                    "placeholder".to_owned(),
                    Value::String("[image]".to_owned()),
                );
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
    use serde_json::{Map, json};

    fn entry(id: &str, parent: Option<&str>, sequence: usize, value: Value) -> PiEntry {
        PiEntry {
            sequence,
            id: id.to_owned(),
            parent_id: parent.map(str::to_owned),
            timestamp: None,
            value,
        }
    }

    fn linear(values: Vec<Value>) -> Vec<PiEntry> {
        values
            .into_iter()
            .enumerate()
            .map(|(sequence, value)| {
                let id = format!("e{sequence}");
                let parent = sequence.checked_sub(1).map(|index| format!("e{index}"));
                PiEntry {
                    sequence,
                    id,
                    parent_id: parent,
                    timestamp: None,
                    value,
                }
            })
            .collect()
    }

    fn clean(values: Vec<Value>) -> Vec<ConversationTurn> {
        let entries = linear(values);
        let branch = entries.iter().collect::<Vec<_>>();
        build_clean_conversation(&branch).0
    }

    fn user(content: Value) -> Value {
        json!({"type":"message", "message":{"role":"user", "content":content}})
    }

    fn text(value: &str) -> Value {
        json!({"type":"text", "text":value})
    }

    fn phased_text(value: &str, phase: &str) -> Value {
        json!({
            "type":"text",
            "text":value,
            "textSignature": serde_json::to_string(&json!({
                "v":1, "id":"msg_example", "phase":phase
            })).unwrap()
        })
    }

    fn assistant(content: Vec<Value>, stop_reason: Option<&str>) -> Value {
        let mut message = Map::new();
        message.insert("role".to_owned(), json!("assistant"));
        message.insert("content".to_owned(), Value::Array(content));
        message.insert("provider".to_owned(), json!("provider-under-test"));
        message.insert("model".to_owned(), json!("model-under-test"));
        if let Some(stop_reason) = stop_reason {
            message.insert("stopReason".to_owned(), json!(stop_reason));
        }
        json!({"type":"message", "message":message})
    }

    fn tool_call() -> Value {
        json!({"type":"toolCall", "id":"tool1", "name":"read", "arguments":{"path":"private"}})
    }

    fn thinking() -> Value {
        json!({"type":"thinking", "thinking":"HIDDEN_REASONING"})
    }

    fn selected_reply(turn: &ConversationTurn) -> Option<&str> {
        turn.final_answers
            .first()
            .or(turn.partial_output.as_ref())
            .map(|event| event.text.as_str())
    }

    #[test]
    fn groups_each_prompt_with_only_its_latest_completed_reply() {
        let turns = clean(vec![
            user(json!("First question")),
            assistant(vec![text("Starting...")], Some("stop")),
            json!({"type":"custom_message", "content":"NOTIFICATION_SECRET"}),
            assistant(vec![text("Reading"), tool_call()], Some("toolUse")),
            json!({"type":"message", "message":{"role":"toolResult", "content":[text("TOOL_OUTPUT_SECRET")]}}),
            assistant(vec![text("Actual answer")], Some("stop")),
            user(json!("Second question")),
            assistant(vec![text("Second answer")], Some("stop")),
        ]);
        assert_eq!(turns.len(), 2);
        assert_eq!(selected_reply(&turns[0]), Some("Actual answer"));
        assert_eq!(turns[0].hidden_replies, 2);
        assert_eq!(selected_reply(&turns[1]), Some("Second answer"));
    }

    #[test]
    fn filters_only_explicit_commentary_blocks_in_a_completed_message() {
        let turns = clean(vec![
            user(json!("Question")),
            assistant(
                vec![
                    thinking(),
                    phased_text("COMMENTARY", "commentary"),
                    phased_text("Final part one", "final_answer"),
                    phased_text("Final part two", "final_answer"),
                ],
                Some("stop"),
            ),
        ]);
        assert_eq!(
            selected_reply(&turns[0]),
            Some("Final part one\n\nFinal part two")
        );
        assert_eq!(turns[0].outcome, TurnOutcome::Completed);
        assert_eq!(turns[0].reply_kind, ReplyKind::Completed);
    }

    #[test]
    fn untagged_providers_and_legacy_signatures_use_normal_completion() {
        let signatures = [
            "msg_legacy",
            "{broken",
            r#"{"v":2,"phase":"commentary"}"#,
            r#"{"v":1,"phase":"future"}"#,
            "null",
        ];
        for signature in signatures {
            let mut block = text("Legacy answer");
            block["textSignature"] = json!(signature);
            assert_eq!(text_phase(&block), None);
            let turns = clean(vec![user(json!("Q")), assistant(vec![block], Some("stop"))]);
            assert_eq!(selected_reply(&turns[0]), Some("Legacy answer"));
        }

        let turns = clean(vec![
            user(json!("Question")),
            assistant(
                vec![thinking(), text("I finished!"), tool_call()],
                Some("toolUse"),
            ),
            assistant(vec![thinking(), text("Plain K3 answer")], Some("stop")),
        ]);
        assert_eq!(selected_reply(&turns[0]), Some("Plain K3 answer"));
    }

    #[test]
    fn commentary_only_and_tool_responses_remain_incomplete() {
        let commentary = clean(vec![
            user(json!("Q")),
            assistant(
                vec![phased_text("Only an update", "commentary")],
                Some("stop"),
            ),
        ]);
        assert_eq!(commentary[0].outcome, TurnOutcome::Incomplete);
        assert_eq!(commentary[0].reply_kind, ReplyKind::Partial);
        assert_eq!(selected_reply(&commentary[0]), Some("Only an update"));

        let with_previous = clean(vec![
            user(json!("Q")),
            assistant(vec![text("Earlier answer")], Some("stop")),
            assistant(vec![text("Continuing..."), tool_call()], Some("toolUse")),
        ]);
        assert_eq!(with_previous[0].reply_kind, ReplyKind::Previous);
        assert_eq!(selected_reply(&with_previous[0]), Some("Earlier answer"));
        assert_eq!(
            with_previous[0].partial_output.as_ref().unwrap().kind,
            EventKind::Commentary
        );
        assert!(
            with_previous[0]
                .partial_output
                .as_ref()
                .unwrap()
                .title
                .as_deref()
                .unwrap()
                .starts_with("Earlier assistant reply")
        );

        let tool_only = clean(vec![
            user(json!("Q")),
            assistant(vec![thinking(), tool_call()], Some("toolUse")),
            json!({"type":"message", "message":{"role":"toolResult", "content":[text("SECRET")]}}),
        ]);
        assert_eq!(selected_reply(&tool_only[0]), None);
        assert_eq!(tool_only[0].outcome, TurnOutcome::Incomplete);
    }

    #[test]
    fn failures_retain_own_partial_or_label_an_earlier_reply() {
        for (reason, outcome) in [
            ("aborted", TurnOutcome::Aborted),
            ("error", TurnOutcome::Error),
            ("length", TurnOutcome::Truncated),
        ] {
            let partial = clean(vec![
                user(json!("Q")),
                assistant(vec![text("Older answer")], Some("stop")),
                assistant(vec![thinking(), text("Partial output")], Some(reason)),
            ]);
            assert_eq!(partial[0].outcome, outcome);
            assert_eq!(partial[0].reply_kind, ReplyKind::Partial);
            assert_eq!(selected_reply(&partial[0]), Some("Partial output"));

            let previous = clean(vec![
                user(json!("Q")),
                assistant(vec![text("Older answer")], Some("stop")),
                assistant(Vec::new(), Some(reason)),
            ]);
            assert_eq!(previous[0].outcome, outcome);
            assert_eq!(previous[0].reply_kind, ReplyKind::Previous);
            assert_eq!(selected_reply(&previous[0]), Some("Older answer"));
        }
    }

    #[test]
    fn status_uses_latest_attempt_time_even_without_text_or_with_an_earlier_reply() {
        for with_previous in [false, true] {
            for reason in ["error", "aborted", "length", "toolUse"] {
                let mut values = vec![user(json!("Question"))];
                if with_previous {
                    values.push(assistant(vec![text("Earlier answer")], Some("stop")));
                }
                values.push(assistant(Vec::new(), Some(reason)));
                let mut entries = linear(values);
                for entry in &mut entries {
                    entry.timestamp = Some(format!("2026-09-09T00:0{}:00Z", entry.sequence));
                }
                let latest = entries.last().unwrap();
                let (turns, events) = build_clean_conversation(&entries.iter().collect::<Vec<_>>());
                let status = events.last().unwrap();
                assert_eq!(status.kind, EventKind::System);
                assert_eq!(status.timestamp, latest.timestamp);
                assert_eq!(status.sequence, latest.sequence);
                if with_previous {
                    let earlier = turns[0].partial_output.as_ref().unwrap();
                    assert_eq!(earlier.timestamp, entries[1].timestamp);
                    assert_ne!(earlier.timestamp, status.timestamp);
                }
            }
        }
    }

    #[test]
    fn successful_retry_replaces_failed_partial_and_status() {
        let turns = clean(vec![
            user(json!("Q")),
            assistant(vec![text("Partial")], Some("error")),
            assistant(vec![text("Recovered")], Some("stop")),
        ]);
        assert_eq!(selected_reply(&turns[0]), Some("Recovered"));
        assert_eq!(turns[0].outcome, TurnOutcome::Completed);
        assert_eq!(turns[0].status, None);
    }

    #[test]
    fn waiting_empty_and_image_prompts_are_preserved_without_base64() {
        let turns = clean(vec![
            user(json!("")),
            user(json!([{ "type":"image", "data":"BASE64_SECRET", "mimeType":"image/png" }])),
            user(json!([
                {"type":"text", "text":"Look"},
                {"type":"image", "data":"ONE"},
                {"type":"image", "data":"TWO"}
            ])),
        ]);
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[0].prompts[0].text, "[Empty user message]");
        assert_eq!(turns[1].prompts[0].text, "[1 image attached]");
        assert_eq!(turns[2].prompts[0].text, "Look\n\n[2 images attached]");
        assert!(
            turns
                .iter()
                .all(|turn| turn.outcome == TurnOutcome::Waiting)
        );
        assert!(!format!("{turns:?}").contains("BASE64_SECRET"));
    }

    #[test]
    fn custom_entries_do_not_split_groups_and_orphan_assistants_are_ignored() {
        let turns = clean(vec![
            assistant(vec![text("Orphan")], Some("stop")),
            user(json!("Q")),
            assistant(vec![text("Waiting")], Some("stop")),
            json!({"type":"custom_message", "id":"notify", "content":"notification"}),
            json!({"type":"custom", "customType":"settings", "data":{"x":1}}),
            assistant(vec![text("Done")], Some("stop")),
            user(json!("<background-task-notification> this is my question")),
        ]);
        assert_eq!(turns.len(), 2);
        assert_eq!(selected_reply(&turns[0]), Some("Done"));
        assert_eq!(selected_reply(&turns[1]), None);
    }

    #[test]
    fn pending_unknown_and_tool_legacy_stops_are_not_success() {
        for reason in ["pending", "future"] {
            let turns = clean(vec![
                user(json!("Q")),
                assistant(vec![text("Not final")], Some(reason)),
            ]);
            assert_eq!(turns[0].outcome, TurnOutcome::Incomplete);
        }
        let empty = clean(vec![
            user(json!("Q")),
            assistant(vec![thinking()], Some("stop")),
        ]);
        assert_eq!(empty[0].outcome, TurnOutcome::Incomplete);

        let legacy = clean(vec![
            user(json!("Q")),
            assistant(vec![text("Legacy")], None),
        ]);
        assert_eq!(legacy[0].outcome, TurnOutcome::Completed);
        let legacy_tool = clean(vec![
            user(json!("Q")),
            assistant(vec![text("Legacy update"), tool_call()], None),
        ]);
        assert_eq!(legacy_tool[0].outcome, TurnOutcome::Incomplete);
    }

    #[test]
    fn active_path_uses_last_leaf_excludes_siblings_and_keeps_compaction_ancestry() {
        let entries = vec![
            entry("u", None, 0, user(json!("Before compaction"))),
            entry(
                "a",
                Some("u"),
                1,
                assistant(vec![text("Original answer")], Some("stop")),
            ),
            entry(
                "sibling",
                Some("u"),
                2,
                assistant(vec![text("Sibling answer")], Some("stop")),
            ),
            entry(
                "compact",
                Some("a"),
                3,
                json!({
                    "type":"compaction", "summary":"summary",
                    "retainedTail":[
                        {"role":"user", "content":"DUPLICATE PROMPT"},
                        {"role":"assistant", "content":[text("DUPLICATE ANSWER")], "stopReason":"stop"}
                    ]
                }),
            ),
            entry("u2", Some("compact"), 4, user(json!("After compaction"))),
            entry(
                "a2",
                Some("u2"),
                5,
                assistant(vec![text("New answer")], Some("stop")),
            ),
        ];
        let active = active_path(&entries);
        let branch = active
            .indices
            .iter()
            .map(|index| &entries[*index])
            .collect::<Vec<_>>();
        let turns = build_clean_conversation(&branch).0;
        assert_eq!(turns.len(), 2);
        assert_eq!(selected_reply(&turns[0]), Some("Original answer"));
        assert_eq!(selected_reply(&turns[1]), Some("New answer"));
        assert!(!format!("{turns:?}").contains("Sibling answer"));
        assert!(!format!("{turns:?}").contains("DUPLICATE"));
    }

    #[test]
    fn corrupt_ancestry_is_bounded_and_diagnosed() {
        let cycle = vec![
            entry("a", Some("b"), 0, json!({"type":"custom"})),
            entry("b", Some("a"), 1, json!({"type":"custom"})),
        ];
        let path = active_path(&cycle);
        assert_eq!(path.corrupt_links, 1);
        assert_eq!(path.indices.len(), 2);

        let missing = vec![entry("leaf", Some("missing"), 0, user(json!("Q")))];
        let path = active_path(&missing);
        assert_eq!(path.corrupt_links, 1);
        assert_eq!(path.indices, vec![0]);
    }

    #[test]
    fn content_images_are_placeholders() {
        let text = content_text(&json!([
            {"type":"text", "text":"hello"},
            {"type":"image", "mimeType":"image/png", "data":"private-base64"}
        ]));
        assert_eq!(text, "hello\n\n[image: image/png]");
        assert!(!text.contains("private-base64"));
    }
}
