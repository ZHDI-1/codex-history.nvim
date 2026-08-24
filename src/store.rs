use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use anyhow::{Context, Result};
use chrono::DateTime;
use serde_json::Value;
use walkdir::WalkDir;

use crate::model::{
    ConversationTurn, EventKind, IndexedPrompt, SearchCandidate, SessionSummary, Transcript,
    TranscriptDiagnostics, TranscriptEvent, TurnOutcome, ViewMode, Workspace,
};

#[derive(Clone, Debug)]
pub struct CodexSource {
    pub home: PathBuf,
    pub include_archived: bool,
}

impl CodexSource {
    pub fn discover(override_home: Option<PathBuf>, include_archived: bool) -> Result<Self> {
        let home = override_home
            .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
            .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
            .context("could not determine the Codex home directory; pass --codex-home")?;
        Ok(Self {
            home,
            include_archived,
        })
    }
}

#[derive(Debug, Default)]
pub struct ScanResult {
    pub workspaces: Vec<Workspace>,
    pub warnings: Vec<String>,
}

pub fn scan(source: &CodexSource) -> Result<ScanResult> {
    let prompts = read_prompt_index(&source.home.join("history.jsonl"));
    let mut warnings = Vec::new();
    let mut sessions = Vec::new();

    scan_dir(
        &source.home.join("sessions"),
        false,
        &prompts,
        &mut sessions,
        &mut warnings,
    );
    if source.include_archived {
        scan_dir(
            &source.home.join("archived_sessions"),
            true,
            &prompts,
            &mut sessions,
            &mut warnings,
        );
    }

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

    if !source.home.exists() {
        warnings.push(format!(
            "Codex home does not exist: {}",
            source.home.display()
        ));
    }

    Ok(ScanResult {
        workspaces,
        warnings,
    })
}

fn scan_dir(
    directory: &Path,
    archived: bool,
    prompts: &HashMap<String, Vec<IndexedPrompt>>,
    sessions: &mut Vec<SessionSummary>,
    warnings: &mut Vec<String>,
) {
    if !directory.exists() {
        return;
    }

    for entry in WalkDir::new(directory).follow_links(false) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                warnings.push(format!("session scan: {error}"));
                continue;
            }
        };
        if !entry.file_type().is_file()
            || entry.path().extension().and_then(|ext| ext.to_str()) != Some("jsonl")
        {
            continue;
        }

        match read_summary(entry.path(), archived, prompts) {
            Ok(summary) => sessions.push(summary),
            Err(error) => warnings.push(format!("{}: {error:#}", entry.path().display())),
        }
    }
}

fn read_summary(
    path: &Path,
    archived: bool,
    prompts: &HashMap<String, Vec<IndexedPrompt>>,
) -> Result<SessionSummary> {
    let file = File::open(path).context("open session")?;
    let metadata = file.metadata().context("read session metadata")?;
    let reader = BufReader::new(file);
    let mut session_meta = None;

    for line in reader.lines().take(256) {
        let line = match line {
            Ok(line) => line,
            Err(_) => continue,
        };
        let value: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if value.get("type").and_then(Value::as_str) == Some("session_meta") {
            session_meta = value.get("payload").cloned();
            break;
        }
    }

    let fallback_id = id_from_filename(path).unwrap_or_else(|| {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("unknown-session")
            .to_owned()
    });
    let payload = session_meta.unwrap_or(Value::Null);
    let id = string_field(&payload, "id")
        .or_else(|| string_field(&payload, "session_id"))
        .unwrap_or(fallback_id);
    let workspace = string_field(&payload, "cwd")
        .filter(|cwd| !cwd.trim().is_empty())
        .unwrap_or_else(|| "(unknown workspace)".to_owned());
    let created_at_ms = string_field(&payload, "timestamp")
        .and_then(|timestamp| DateTime::parse_from_rfc3339(&timestamp).ok())
        .map(|time| time.timestamp_millis())
        .or_else(|| {
            metadata
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|duration| duration.as_millis() as i64)
        })
        .unwrap_or_default();

    let agent_path = payload
        .get("source")
        .and_then(|source| source.get("subagent"))
        .and_then(|subagent| subagent.get("thread_spawn"))
        .and_then(|spawn| spawn.get("agent_path"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(SessionSummary {
        id: id.clone(),
        path: path.to_path_buf(),
        workspace,
        created_at_ms,
        source: source_label(&payload),
        cli_version: string_field(&payload, "cli_version"),
        agent_path,
        archived,
        size_bytes: metadata.len(),
        prompts: prompts.get(&id).cloned().unwrap_or_default(),
    })
}

pub fn load_transcript(session: &SessionSummary) -> Result<Transcript> {
    let file = File::open(&session.path)
        .with_context(|| format!("open session {}", session.path.display()))?;
    let reader = BufReader::new(file);
    let mut events = Vec::new();
    let mut message_fallbacks = Vec::new();
    let mut observed_users = Vec::new();
    let mut lifecycle = LifecycleData::default();
    let mut compacted_windows = 0;
    let mut malformed_lines = 0;

    for (sequence, line) in reader.lines().enumerate() {
        let line = match line {
            Ok(line) => line,
            Err(_) => {
                malformed_lines += 1;
                continue;
            }
        };
        let value: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(_) => {
                malformed_lines += 1;
                continue;
            }
        };
        let timestamp = value
            .get("timestamp")
            .and_then(Value::as_str)
            .map(str::to_owned);
        match value.get("type").and_then(Value::as_str) {
            Some("response_item") => {
                if let Some(event) = parse_response_item(
                    value.get("payload").unwrap_or(&Value::Null),
                    sequence,
                    timestamp,
                ) {
                    events.push(event);
                }
            }
            Some("event_msg") => {
                let payload = value.get("payload").unwrap_or(&Value::Null);
                if payload.get("type").and_then(Value::as_str) == Some("user_message") {
                    let text = payload
                        .get("message")
                        .or_else(|| payload.get("text"))
                        .map(value_text)
                        .unwrap_or_default();
                    observed_users.push(ObservedUserMessage {
                        sequence,
                        timestamp: timestamp.clone(),
                        turn_id: lifecycle.active_turns.last().cloned(),
                        text,
                    });
                }
                if let Some(event) = parse_event_message(payload, sequence, timestamp.clone()) {
                    message_fallbacks.push(event);
                }
                if let Some(event) =
                    parse_lifecycle_event(payload, sequence, timestamp, &mut lifecycle)
                {
                    events.push(event);
                }
            }
            Some("compacted") => {
                compacted_windows += 1;
                events.push(TranscriptEvent {
                    sequence,
                    timestamp,
                    turn_id: None,
                    kind: EventKind::System,
                    title: Some("Context compacted".to_owned()),
                    text: "Codex compacted earlier context at this point in the session. The prior rollout records remain available in full history.".to_owned(),
                    clean_text: None,
                });
            }
            _ => {}
        }
    }

    merge_message_fallbacks(&mut events, message_fallbacks);
    events.sort_by_key(|event| event.sequence);
    let (turns, clean_events, mut diagnostics) =
        build_conversation(&events, &observed_users, &session.prompts, &lifecycle);
    diagnostics.compacted_windows = compacted_windows;

    Ok(Transcript {
        session: session.clone(),
        events,
        clean_events,
        turns,
        diagnostics,
        malformed_lines,
    })
}

pub fn global_search_candidates(
    workspaces: &[Workspace],
    mode: ViewMode,
) -> (Vec<SearchCandidate>, Vec<String>) {
    let mut candidates = Vec::new();
    let mut warnings = Vec::new();
    for session in workspaces
        .iter()
        .flat_map(|workspace| workspace.sessions.iter())
    {
        let transcript = match load_transcript(session) {
            Ok(transcript) => transcript,
            Err(error) => {
                warnings.push(format!("{}: {error:#}", session.path.display()));
                continue;
            }
        };
        for (event_index, event) in transcript.visible_events(mode).enumerate() {
            candidates.push(SearchCandidate {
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

#[derive(Clone, Debug)]
struct ObservedUserMessage {
    sequence: usize,
    timestamp: Option<String>,
    turn_id: Option<String>,
    text: String,
}

#[derive(Clone, Debug, Default)]
struct LifecycleInfo {
    started: bool,
    completed: bool,
    aborted_reason: Option<String>,
    rolled_back: bool,
    last_agent_message: Option<String>,
    last_sequence: usize,
    last_timestamp: Option<String>,
}

impl LifecycleInfo {
    fn outcome(&self) -> TurnOutcome {
        if self.rolled_back {
            TurnOutcome::RolledBack
        } else if self.aborted_reason.is_some() {
            TurnOutcome::Aborted
        } else if self.completed {
            TurnOutcome::Completed
        } else if self.started {
            TurnOutcome::InProgress
        } else {
            TurnOutcome::Unknown
        }
    }
}

#[derive(Clone, Debug, Default)]
struct LifecycleData {
    turns: HashMap<String, LifecycleInfo>,
    active_turns: Vec<String>,
    aborted_events: usize,
}

fn parse_response_item(
    payload: &Value,
    sequence: usize,
    timestamp: Option<String>,
) -> Option<TranscriptEvent> {
    let item_type = payload.get("type")?.as_str()?;
    let (kind, title, text, clean_text) = match item_type {
        "message" => {
            let role = payload
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let content = content_text(payload.get("content").unwrap_or(&Value::Null));
            match role {
                "user" => (
                    EventKind::User,
                    None,
                    content.clone(),
                    last_content_text(payload.get("content")?),
                ),
                "developer" | "system" => (EventKind::Developer, None, content, None),
                "assistant" => {
                    let phase = payload.get("phase").and_then(Value::as_str);
                    let kind = if phase == Some("commentary") {
                        EventKind::Commentary
                    } else {
                        EventKind::Answer
                    };
                    (kind, None, content, None)
                }
                other => (
                    EventKind::System,
                    Some(format!("Message from {other}")),
                    content,
                    None,
                ),
            }
        }
        "reasoning" => {
            let text = content_text(payload.get("summary").unwrap_or(&Value::Null));
            let text = if text.is_empty() {
                "Reasoning content is encrypted or was not recorded as readable text.".to_owned()
            } else {
                text
            };
            (EventKind::Reasoning, None, text, None)
        }
        "function_call" | "custom_tool_call" => {
            let name = payload
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("unknown tool");
            let input = payload
                .get("arguments")
                .or_else(|| payload.get("input"))
                .map(value_text)
                .unwrap_or_default();
            (
                EventKind::ToolCall,
                Some(name.to_owned()),
                pretty_json_string(&input),
                None,
            )
        }
        "function_call_output" | "custom_tool_call_output" => (
            EventKind::ToolResult,
            payload
                .get("call_id")
                .and_then(Value::as_str)
                .map(|id| format!("call {}", &id[..id.len().min(12)])),
            payload.get("output").map(value_text).unwrap_or_default(),
            None,
        ),
        "agent_message" => (
            EventKind::Commentary,
            Some("Agent message".to_owned()),
            content_text(payload.get("content").unwrap_or(&Value::Null)),
            None,
        ),
        _ => return None,
    };

    let turn_id = payload
        .get("internal_chat_message_metadata_passthrough")
        .and_then(|metadata| metadata.get("turn_id"))
        .or_else(|| payload.get("turn_id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some(TranscriptEvent {
        sequence,
        timestamp,
        turn_id,
        kind,
        title,
        text,
        clean_text,
    })
}

fn parse_event_message(
    payload: &Value,
    sequence: usize,
    timestamp: Option<String>,
) -> Option<TranscriptEvent> {
    let event_type = payload.get("type")?.as_str()?;
    let text = payload
        .get("message")
        .or_else(|| payload.get("text"))
        .map(value_text)
        .unwrap_or_default();
    match event_type {
        "user_message" => Some(TranscriptEvent {
            sequence,
            timestamp,
            turn_id: payload
                .get("turn_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            kind: EventKind::User,
            title: None,
            clean_text: Some(text.clone()),
            text,
        }),
        "agent_message" => Some(TranscriptEvent {
            sequence,
            timestamp,
            turn_id: payload
                .get("turn_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            kind: if payload.get("phase").and_then(Value::as_str) == Some("commentary") {
                EventKind::Commentary
            } else {
                EventKind::Answer
            },
            title: None,
            clean_text: None,
            text,
        }),
        _ => None,
    }
}

fn parse_lifecycle_event(
    payload: &Value,
    sequence: usize,
    timestamp: Option<String>,
    lifecycle: &mut LifecycleData,
) -> Option<TranscriptEvent> {
    let event_type = payload.get("type")?.as_str()?;
    match event_type {
        "task_started" => {
            let turn_id = string_field(payload, "turn_id")?;
            if !lifecycle.active_turns.contains(&turn_id) {
                lifecycle.active_turns.push(turn_id.clone());
            }
            let info = lifecycle.turns.entry(turn_id.clone()).or_default();
            info.started = true;
            info.last_sequence = sequence;
            info.last_timestamp = timestamp.clone();
            Some(system_event(
                sequence,
                timestamp,
                Some(turn_id),
                "Turn started",
                "Codex started processing this turn.",
            ))
        }
        "task_complete" => {
            let turn_id = string_field(payload, "turn_id")?;
            let info = lifecycle.turns.entry(turn_id.clone()).or_default();
            info.completed = true;
            info.last_agent_message = string_field(payload, "last_agent_message")
                .filter(|message| !message.trim().is_empty());
            info.last_sequence = sequence;
            info.last_timestamp = timestamp.clone();
            Some(system_event(
                sequence,
                timestamp,
                Some(turn_id),
                "Turn completed",
                "Codex marked this turn complete.",
            ))
        }
        "turn_aborted" => {
            let turn_id = string_field(payload, "turn_id")?;
            let reason = payload
                .get("reason")
                .map(value_text)
                .filter(|reason| !reason.trim().is_empty())
                .unwrap_or_else(|| "No reason was recorded".to_owned());
            let info = lifecycle.turns.entry(turn_id.clone()).or_default();
            info.aborted_reason = Some(reason.clone());
            info.last_sequence = sequence;
            info.last_timestamp = timestamp.clone();
            lifecycle.aborted_events += 1;
            Some(system_event(
                sequence,
                timestamp,
                Some(turn_id),
                "Turn aborted",
                &format!("Codex aborted this turn: {reason}."),
            ))
        }
        "thread_rolled_back" => {
            let count = payload
                .get("num_turns")
                .and_then(Value::as_u64)
                .unwrap_or(1) as usize;
            for _ in 0..count {
                let Some(turn_id) = lifecycle.active_turns.pop() else {
                    break;
                };
                let info = lifecycle.turns.entry(turn_id).or_default();
                info.rolled_back = true;
                info.last_sequence = sequence;
                info.last_timestamp = timestamp.clone();
            }
            Some(system_event(
                sequence,
                timestamp,
                None,
                "Thread rolled back",
                &format!(
                    "Codex rolled back {count} prior turn{}.",
                    if count == 1 { "" } else { "s" }
                ),
            ))
        }
        _ => None,
    }
}

fn system_event(
    sequence: usize,
    timestamp: Option<String>,
    turn_id: Option<String>,
    title: &str,
    text: &str,
) -> TranscriptEvent {
    TranscriptEvent {
        sequence,
        timestamp,
        turn_id,
        kind: EventKind::System,
        title: Some(title.to_owned()),
        text: text.to_owned(),
        clean_text: None,
    }
}

fn merge_message_fallbacks(events: &mut Vec<TranscriptEvent>, fallbacks: Vec<TranscriptEvent>) {
    for fallback in fallbacks {
        let duplicate = events.iter().any(|event| {
            event.kind == fallback.kind
                && (event.text == fallback.text
                    || event.clean_text.as_deref() == Some(fallback.text.as_str()))
                && event.sequence.abs_diff(fallback.sequence) <= 4
        });
        if !duplicate {
            events.push(fallback);
        }
    }
}

fn build_conversation(
    events: &[TranscriptEvent],
    observed_users: &[ObservedUserMessage],
    indexed_prompts: &[IndexedPrompt],
    lifecycle: &LifecycleData,
) -> (
    Vec<ConversationTurn>,
    Vec<TranscriptEvent>,
    TranscriptDiagnostics,
) {
    let user_indices = events
        .iter()
        .enumerate()
        .filter(|(_, event)| event.kind == EventKind::User)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let mut used_users = HashSet::new();
    let mut human_prompts = Vec::new();

    for observed in observed_users {
        let matched = best_user_match(events, &user_indices, &used_users, &observed.text)
            .map(|event_index| {
                used_users.insert(event_index);
                let mut event = events[event_index].clone();
                if event.turn_id.is_none() {
                    event.turn_id = observed.turn_id.clone();
                }
                event.text = observed.text.clone();
                event.clean_text = None;
                event
            })
            .unwrap_or_else(|| TranscriptEvent {
                sequence: observed.sequence,
                timestamp: observed.timestamp.clone(),
                turn_id: observed.turn_id.clone(),
                kind: EventKind::User,
                title: Some("Recovered from rollout user event".to_owned()),
                text: observed.text.clone(),
                clean_text: None,
            });
        human_prompts.push(matched);
    }

    let mut consumed_index = HashSet::new();
    for human in &human_prompts {
        if let Some(index) = indexed_prompts
            .iter()
            .enumerate()
            .find(|(index, prompt)| !consumed_index.contains(index) && prompt.text == human.text)
            .map(|(index, _)| index)
        {
            consumed_index.insert(index);
        }
    }

    let mut duplicate_indexed_prompts = 0;
    let mut recovered_indexed_prompts = 0;
    for (prompt_index, prompt) in indexed_prompts.iter().enumerate() {
        if consumed_index.contains(&prompt_index) {
            continue;
        }
        if let Some(event_index) = best_user_match(events, &user_indices, &used_users, &prompt.text)
        {
            used_users.insert(event_index);
            consumed_index.insert(prompt_index);
            let mut event = events[event_index].clone();
            event.text = prompt.text.clone();
            event.clean_text = None;
            human_prompts.push(event);
        } else if human_prompts.iter().any(|event| event.text == prompt.text) {
            duplicate_indexed_prompts += 1;
        } else {
            recovered_indexed_prompts += 1;
            human_prompts.push(TranscriptEvent {
                sequence: recovered_sequence(prompt, events),
                timestamp: prompt
                    .timestamp_secs
                    .and_then(|timestamp| DateTime::from_timestamp(timestamp, 0))
                    .map(|timestamp| timestamp.to_rfc3339()),
                turn_id: None,
                kind: EventKind::User,
                title: Some("Recovered from prompt index".to_owned()),
                text: prompt.text.clone(),
                clean_text: None,
            });
        }
    }

    if observed_users.is_empty() && indexed_prompts.is_empty() {
        for event_index in user_indices {
            if used_users.insert(event_index) {
                let event = &events[event_index];
                let candidate = event.clean_text.as_deref().unwrap_or(&event.text);
                if !looks_like_context_wrapper(candidate) {
                    let mut clean = event.clone();
                    clean.text = candidate.to_owned();
                    clean.clean_text = None;
                    human_prompts.push(clean);
                }
            }
        }
    }

    human_prompts.sort_by_key(|event| event.sequence);
    let mut turns = group_human_prompts(human_prompts);
    assign_turn_outputs(&mut turns, events, lifecycle);
    turns.sort_by_key(|turn| turn.sequence);
    let clean_events = flatten_clean_turns(&turns);
    let rolled_back_turns = lifecycle
        .turns
        .values()
        .filter(|info| info.rolled_back)
        .count();
    let diagnostics = TranscriptDiagnostics {
        indexed_prompt_count: indexed_prompts.len(),
        rollout_user_message_count: observed_users.len(),
        duplicate_indexed_prompts,
        recovered_indexed_prompts,
        aborted_turns: lifecycle.aborted_events,
        rolled_back_turns,
        compacted_windows: 0,
    };
    (turns, clean_events, diagnostics)
}

fn best_user_match(
    events: &[TranscriptEvent],
    user_indices: &[usize],
    used_users: &HashSet<usize>,
    prompt: &str,
) -> Option<usize> {
    user_indices
        .iter()
        .copied()
        .filter(|index| !used_users.contains(index))
        .filter_map(|index| {
            let event = &events[index];
            let quality = if event.text == prompt {
                0
            } else if event.clean_text.as_deref() == Some(prompt) {
                1
            } else if !prompt.is_empty() && event.text.contains(prompt) {
                2
            } else {
                return None;
            };
            Some((quality, event.sequence, index))
        })
        .min()
        .map(|(_, _, index)| index)
}

fn recovered_sequence(prompt: &IndexedPrompt, events: &[TranscriptEvent]) -> usize {
    let Some(prompt_timestamp) = prompt.timestamp_secs else {
        return events
            .last()
            .map(|event| event.sequence.saturating_add(1))
            .unwrap_or_default();
    };
    events
        .iter()
        .find(|event| {
            event
                .timestamp
                .as_deref()
                .and_then(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok())
                .is_some_and(|timestamp| timestamp.timestamp() >= prompt_timestamp)
        })
        .map(|event| event.sequence)
        .unwrap_or_else(|| {
            events
                .last()
                .map(|event| event.sequence.saturating_add(1))
                .unwrap_or_default()
        })
}

fn looks_like_context_wrapper(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("<environment_context>")
        || trimmed.starts_with("<environment>")
        || trimmed.starts_with("<turn_aborted>")
}

fn group_human_prompts(prompts: Vec<TranscriptEvent>) -> Vec<ConversationTurn> {
    let mut turns: Vec<ConversationTurn> = Vec::new();
    for prompt in prompts {
        let existing = prompt.turn_id.as_ref().and_then(|turn_id| {
            turns
                .iter()
                .position(|turn| turn.turn_id.as_ref() == Some(turn_id))
        });
        if let Some(index) = existing {
            turns[index].prompts.push(prompt);
        } else {
            turns.push(ConversationTurn {
                turn_id: prompt.turn_id.clone(),
                sequence: prompt.sequence,
                prompts: vec![prompt],
                final_answers: Vec::new(),
                partial_output: None,
                outcome: TurnOutcome::Unknown,
                status: None,
            });
        }
    }
    turns
}

fn assign_turn_outputs(
    turns: &mut [ConversationTurn],
    events: &[TranscriptEvent],
    lifecycle: &LifecycleData,
) {
    let turn_starts = turns.iter().map(|turn| turn.sequence).collect::<Vec<_>>();
    for event in events {
        if !matches!(event.kind, EventKind::Answer | EventKind::Commentary) {
            continue;
        }
        let target = match event.turn_id.as_ref() {
            Some(turn_id) => turns
                .iter()
                .position(|turn| turn.turn_id.as_ref() == Some(turn_id)),
            None => turn_for_sequence(&turn_starts, event.sequence),
        };
        let Some(index) = target else {
            continue;
        };
        match event.kind {
            EventKind::Answer => turns[index].final_answers.push(event.clone()),
            EventKind::Commentary => {
                let is_primary = event.title.as_deref() != Some("Agent message");
                if is_primary || turns[index].partial_output.is_none() {
                    turns[index].partial_output = Some(event.clone());
                }
            }
            _ => {}
        }
    }

    for turn in turns {
        let info = turn
            .turn_id
            .as_ref()
            .and_then(|turn_id| lifecycle.turns.get(turn_id));
        if turn.final_answers.is_empty()
            && let Some(info) = info
            && let Some(message) = &info.last_agent_message
        {
            turn.final_answers.push(TranscriptEvent {
                sequence: info.last_sequence,
                timestamp: info.last_timestamp.clone(),
                turn_id: turn.turn_id.clone(),
                kind: EventKind::Answer,
                title: Some("Recovered from task completion".to_owned()),
                text: message.clone(),
                clean_text: None,
            });
        }
        turn.outcome = info.map(LifecycleInfo::outcome).unwrap_or_else(|| {
            if turn.final_answers.is_empty() {
                TurnOutcome::Unknown
            } else {
                TurnOutcome::Completed
            }
        });
        turn.status = turn_status(turn.outcome, info, turn.final_answers.is_empty());
    }
}

fn turn_for_sequence(turn_starts: &[usize], sequence: usize) -> Option<usize> {
    turn_starts
        .iter()
        .enumerate()
        .rev()
        .find(|(_, start)| **start <= sequence)
        .map(|(index, _)| index)
}

fn turn_status(
    outcome: TurnOutcome,
    info: Option<&LifecycleInfo>,
    missing_final: bool,
) -> Option<String> {
    match outcome {
        TurnOutcome::Completed if missing_final => {
            Some("Codex completed this turn, but no final answer was recorded.".to_owned())
        }
        TurnOutcome::Completed => None,
        TurnOutcome::Aborted => Some(format!(
            "Codex aborted this turn: {}.",
            info.and_then(|info| info.aborted_reason.as_deref())
                .unwrap_or("no reason was recorded")
        )),
        TurnOutcome::RolledBack => Some(
            "Codex rolled this turn back. Its messages remain visible because the rollout log is append-only."
                .to_owned(),
        ),
        TurnOutcome::InProgress => Some("This turn was still in progress when read.".to_owned()),
        TurnOutcome::Unknown if missing_final => {
            Some("No final answer or terminal turn status was recorded.".to_owned())
        }
        TurnOutcome::Unknown => None,
    }
}

fn flatten_clean_turns(turns: &[ConversationTurn]) -> Vec<TranscriptEvent> {
    let mut clean = Vec::new();
    for turn in turns {
        for (index, prompt) in turn.prompts.iter().enumerate() {
            let mut prompt = prompt.clone();
            prompt.clean_text = None;
            if index > 0 {
                prompt.title = Some("Steering or queued prompt".to_owned());
            }
            clean.push(prompt);
        }
        clean.extend(turn.final_answers.iter().cloned());
        if turn.final_answers.is_empty()
            && let Some(partial) = &turn.partial_output
        {
            let mut partial = partial.clone();
            partial.title = Some("Partial assistant output".to_owned());
            clean.push(partial);
        }
        if let Some(status) = &turn.status {
            clean.push(system_event(
                turn.final_answers
                    .last()
                    .or(turn.partial_output.as_ref())
                    .map(|event| event.sequence.saturating_add(1))
                    .unwrap_or(turn.sequence.saturating_add(1)),
                turn.final_answers
                    .last()
                    .or(turn.partial_output.as_ref())
                    .and_then(|event| event.timestamp.clone()),
                turn.turn_id.clone(),
                match turn.outcome {
                    TurnOutcome::Aborted => "Turn aborted",
                    TurnOutcome::RolledBack => "Turn rolled back",
                    TurnOutcome::InProgress => "Turn in progress",
                    TurnOutcome::Completed | TurnOutcome::Unknown => "No final answer",
                },
                status,
            ));
        }
    }
    clean
}

fn read_prompt_index(path: &Path) -> HashMap<String, Vec<IndexedPrompt>> {
    let Ok(file) = File::open(path) else {
        return HashMap::new();
    };
    let mut prompts: HashMap<String, Vec<IndexedPrompt>> = HashMap::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = value.get("session_id").and_then(Value::as_str) else {
            continue;
        };
        let Some(text) = value.get("text").and_then(Value::as_str) else {
            continue;
        };
        prompts
            .entry(id.to_owned())
            .or_default()
            .push(IndexedPrompt {
                timestamp_secs: value.get("ts").and_then(Value::as_i64),
                text: text.to_owned(),
            });
    }
    prompts
}

fn content_text(value: &Value) -> String {
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                item.get("text")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| {
                        item.get("type")
                            .and_then(Value::as_str)
                            .filter(|kind| kind.contains("image"))
                            .map(|_| "[image]".to_owned())
                    })
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

fn last_content_text(value: &Value) -> Option<String> {
    value
        .as_array()?
        .iter()
        .rev()
        .find_map(|item| item.get("text").and_then(Value::as_str).map(str::to_owned))
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(_) => content_text(value),
        Value::Null => String::new(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

fn pretty_json_string(value: &str) -> String {
    serde_json::from_str::<Value>(value)
        .ok()
        .and_then(|value| serde_json::to_string_pretty(&value).ok())
        .unwrap_or_else(|| value.to_owned())
}

fn string_field(value: &Value, field: &str) -> Option<String> {
    value.get(field).and_then(Value::as_str).map(str::to_owned)
}

fn source_label(payload: &Value) -> String {
    let Some(source) = payload.get("source") else {
        return "codex".to_owned();
    };
    if let Some(source) = source.as_str() {
        return source.to_owned();
    }
    if source.get("subagent").is_some() {
        return "subagent".to_owned();
    }
    source
        .as_object()
        .and_then(|object| object.keys().next())
        .cloned()
        .unwrap_or_else(|| "codex".to_owned())
}

fn id_from_filename(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let bytes = stem.as_bytes();
    for start in 0..bytes.len().saturating_sub(35) {
        let Ok(candidate) = std::str::from_utf8(&bytes[start..start + 36]) else {
            continue;
        };
        if candidate.char_indices().all(|(index, ch)| match index {
            8 | 13 | 18 | 23 => ch == '-',
            _ => ch.is_ascii_hexdigit(),
        }) {
            return Some(candidate.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_uuid_from_rollout_name() {
        let path =
            Path::new("rollout-2026-08-21T11-32-58-01a02261-0360-7f23-a968-1045afc7dd6b.jsonl");
        assert_eq!(
            id_from_filename(path).as_deref(),
            Some("01a02261-0360-7f23-a968-1045afc7dd6b")
        );
    }

    #[test]
    fn pretty_prints_json_tool_input() {
        assert_eq!(pretty_json_string(r#"{"a":1}"#), "{\n  \"a\": 1\n}");
    }

    #[test]
    fn turn_builder_prefers_rollout_users_and_deduplicates_prompt_index() {
        let event = |sequence, kind, turn: &str, text: &str| TranscriptEvent {
            sequence,
            timestamp: None,
            turn_id: Some(turn.to_owned()),
            kind,
            title: None,
            text: text.to_owned(),
            clean_text: None,
        };
        let events = vec![
            event(0, EventKind::User, "internal", "internal context"),
            event(
                1,
                EventKind::User,
                "human-1",
                "expanded slash command for /review",
            ),
            event(2, EventKind::Answer, "human-1", "first answer"),
            event(3, EventKind::User, "human-2", "second prompt"),
            event(4, EventKind::Answer, "human-2", "second answer"),
        ];
        let observed = vec![
            ObservedUserMessage {
                sequence: 1,
                timestamp: None,
                turn_id: Some("human-1".to_owned()),
                text: "/review".to_owned(),
            },
            ObservedUserMessage {
                sequence: 3,
                timestamp: None,
                turn_id: Some("human-2".to_owned()),
                text: "second prompt".to_owned(),
            },
        ];
        let indexed = vec![
            IndexedPrompt {
                timestamp_secs: Some(1),
                text: "/review".to_owned(),
            },
            IndexedPrompt {
                timestamp_secs: Some(2),
                text: "/review".to_owned(),
            },
            IndexedPrompt {
                timestamp_secs: Some(3),
                text: "second prompt".to_owned(),
            },
        ];
        let (turns, clean, diagnostics) =
            build_conversation(&events, &observed, &indexed, &LifecycleData::default());

        let clean = clean
            .iter()
            .filter(|event| matches!(event.kind, EventKind::User | EventKind::Answer))
            .map(|event| event.text.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            clean,
            vec!["/review", "first answer", "second prompt", "second answer"]
        );
        assert_eq!(turns.len(), 2);
        assert_eq!(diagnostics.duplicate_indexed_prompts, 1);
        assert_eq!(diagnostics.recovered_indexed_prompts, 0);
        assert_eq!(events.len(), 5, "full events must not be synthesized");
    }

    #[test]
    fn rollbacks_pop_the_logical_turn_stack() {
        let mut lifecycle = LifecycleData::default();
        for (sequence, turn_id) in [(0, "a"), (1, "b")] {
            parse_lifecycle_event(
                &serde_json::json!({ "type": "task_started", "turn_id": turn_id }),
                sequence,
                None,
                &mut lifecycle,
            );
        }
        parse_lifecycle_event(
            &serde_json::json!({ "type": "thread_rolled_back", "num_turns": 1 }),
            2,
            None,
            &mut lifecycle,
        );
        parse_lifecycle_event(
            &serde_json::json!({ "type": "task_started", "turn_id": "c" }),
            3,
            None,
            &mut lifecycle,
        );
        parse_lifecycle_event(
            &serde_json::json!({ "type": "thread_rolled_back", "num_turns": 2 }),
            4,
            None,
            &mut lifecycle,
        );

        assert!(lifecycle.turns["a"].rolled_back);
        assert!(lifecycle.turns["b"].rolled_back);
        assert!(lifecycle.turns["c"].rolled_back);
        assert!(lifecycle.active_turns.is_empty());
    }

    #[test]
    fn rollout_user_event_can_carry_lifecycle_turn_id_without_response_user() {
        let events = vec![TranscriptEvent {
            sequence: 2,
            timestamp: None,
            turn_id: Some("turn-1".to_owned()),
            kind: EventKind::Answer,
            title: None,
            text: "answer".to_owned(),
            clean_text: None,
        }];
        let observed = vec![ObservedUserMessage {
            sequence: 1,
            timestamp: None,
            turn_id: Some("turn-1".to_owned()),
            text: "remote prompt".to_owned(),
        }];
        let (turns, clean, _) =
            build_conversation(&events, &observed, &[], &LifecycleData::default());

        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].final_answers.len(), 1);
        assert_eq!(
            clean
                .iter()
                .map(|event| event.text.as_str())
                .collect::<Vec<_>>(),
            vec!["remote prompt", "answer"]
        );
    }
}
