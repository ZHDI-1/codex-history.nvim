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

use crate::model::{EventKind, SessionSummary, Transcript, TranscriptEvent, Workspace};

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
    prompts: &HashMap<String, Vec<String>>,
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
    prompts: &HashMap<String, Vec<String>>,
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
    let mut fallbacks = Vec::new();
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
                if let Some(event) = parse_event_message(
                    value.get("payload").unwrap_or(&Value::Null),
                    sequence,
                    timestamp,
                ) {
                    fallbacks.push(event);
                }
            }
            Some("compacted") => events.push(TranscriptEvent {
                sequence,
                timestamp,
                turn_id: None,
                kind: EventKind::System,
                title: Some("Context compacted".to_owned()),
                text: "Codex compacted earlier context at this point in the session.".to_owned(),
                clean_text: None,
                include_in_clean: false,
            }),
            _ => {}
        }
    }

    let has_user = events.iter().any(|event| event.kind == EventKind::User);
    let has_answer = events.iter().any(|event| event.kind == EventKind::Answer);
    let has_commentary = events
        .iter()
        .any(|event| event.kind == EventKind::Commentary);
    for fallback in fallbacks {
        let needed = match fallback.kind {
            EventKind::User => !has_user,
            EventKind::Answer => !has_answer,
            EventKind::Commentary => !has_commentary,
            _ => false,
        };
        if needed {
            events.push(fallback);
        }
    }
    events.sort_by_key(|event| event.sequence);
    classify_clean_conversation(&mut events, &session.prompts);

    Ok(Transcript {
        session: session.clone(),
        events,
        malformed_lines,
    })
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
        include_in_clean: false,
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
            include_in_clean: true,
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
            include_in_clean: true,
        }),
        _ => None,
    }
}

fn classify_clean_conversation(events: &mut Vec<TranscriptEvent>, prompts: &[String]) {
    if prompts.is_empty() {
        let mut last_user_was_clean = false;
        for event in events {
            match event.kind {
                EventKind::User => {
                    event.include_in_clean = true;
                    if event.clean_text.is_none() {
                        event.clean_text = Some(event.text.clone());
                    }
                    last_user_was_clean = true;
                }
                EventKind::Answer => event.include_in_clean = last_user_was_clean,
                _ => {}
            }
        }
        return;
    }

    for event in events.iter_mut() {
        if matches!(event.kind, EventKind::User | EventKind::Answer) {
            event.include_in_clean = false;
        }
        if event.kind == EventKind::User {
            event.clean_text = None;
        }
    }

    let user_indices = events
        .iter()
        .enumerate()
        .filter(|(_, event)| event.kind == EventKind::User)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let mut assignments = vec![Vec::<String>::new(); events.len()];
    let mut pending = Vec::<usize>::new();
    let mut prompt_cursor = 0;
    let answered_turn_ids = events
        .iter()
        .filter(|event| event.kind == EventKind::Answer)
        .filter_map(|event| event.turn_id.clone())
        .collect::<HashSet<_>>();

    for event_index in user_indices {
        let text = &events[event_index].text;
        let next_match =
            (prompt_cursor..prompts.len()).find(|index| text.contains(prompts[*index].as_str()));
        let Some(match_index) = next_match else {
            pending.push(event_index);
            continue;
        };

        let gap = match_index - prompt_cursor;
        for pending_event_index in
            take_pending_candidates(&mut pending, gap, events, &answered_turn_ids)
        {
            assignments[pending_event_index].push(prompts[prompt_cursor].clone());
            prompt_cursor += 1;
        }
        while prompt_cursor < match_index {
            assignments[event_index].push(prompts[prompt_cursor].clone());
            prompt_cursor += 1;
        }

        while prompt_cursor < prompts.len() && text.contains(prompts[prompt_cursor].as_str()) {
            assignments[event_index].push(prompts[prompt_cursor].clone());
            prompt_cursor += 1;
        }
    }

    let remaining = prompts.len() - prompt_cursor;
    for pending_event_index in
        take_pending_candidates(&mut pending, remaining, events, &answered_turn_ids)
    {
        assignments[pending_event_index].push(prompts[prompt_cursor].clone());
        prompt_cursor += 1;
    }

    let mut expanded = Vec::with_capacity(events.len() + prompts.len());
    let mut human_turn_ids = HashSet::new();
    for (event_index, event) in events.drain(..).enumerate() {
        let assigned = std::mem::take(&mut assignments[event_index]);
        if event.kind == EventKind::User && !assigned.is_empty() {
            for (assignment_index, prompt) in assigned.into_iter().enumerate() {
                let mut clean_event = event.clone();
                clean_event.clean_text = Some(prompt.clone());
                clean_event.include_in_clean = true;
                if assignment_index > 0 {
                    clean_event.text = prompt;
                }
                if let Some(turn_id) = &clean_event.turn_id {
                    human_turn_ids.insert(turn_id.clone());
                }
                expanded.push(clean_event);
            }
        } else {
            expanded.push(event);
        }
    }

    while prompt_cursor < prompts.len() {
        let sequence = expanded
            .last()
            .map(|event| event.sequence.saturating_add(1))
            .unwrap_or_default();
        let prompt = prompts[prompt_cursor].clone();
        expanded.push(TranscriptEvent {
            sequence,
            timestamp: None,
            turn_id: None,
            kind: EventKind::User,
            title: Some("Recovered from prompt index".to_owned()),
            text: prompt.clone(),
            clean_text: Some(prompt),
            include_in_clean: true,
        });
        prompt_cursor += 1;
    }

    let mut clean_turn_open = false;
    for event in &mut expanded {
        match event.kind {
            EventKind::User if event.include_in_clean => clean_turn_open = true,
            EventKind::Answer => {
                event.include_in_clean = event
                    .turn_id
                    .as_ref()
                    .map(|turn_id| human_turn_ids.contains(turn_id))
                    .unwrap_or(clean_turn_open);
                if event.include_in_clean {
                    clean_turn_open = false;
                }
            }
            _ => {}
        }
    }
    *events = expanded;
}

fn take_pending_candidates(
    pending: &mut Vec<usize>,
    count: usize,
    events: &[TranscriptEvent],
    answered_turn_ids: &HashSet<String>,
) -> Vec<usize> {
    let target = count.min(pending.len());
    if target == 0 {
        return Vec::new();
    }

    let mut selected_positions = Vec::with_capacity(target);
    for position in (0..pending.len()).rev() {
        let preferred = events[pending[position]]
            .turn_id
            .as_ref()
            .is_some_and(|turn_id| answered_turn_ids.contains(turn_id));
        if preferred {
            selected_positions.push(position);
            if selected_positions.len() == target {
                break;
            }
        }
    }
    if selected_positions.len() < target {
        for position in (0..pending.len()).rev() {
            if !selected_positions.contains(&position) {
                selected_positions.push(position);
                if selected_positions.len() == target {
                    break;
                }
            }
        }
    }

    selected_positions.sort_unstable();
    let selected = selected_positions
        .iter()
        .map(|position| pending[*position])
        .collect::<Vec<_>>();
    for position in selected_positions.into_iter().rev() {
        pending.remove(position);
    }
    selected
}

fn read_prompt_index(path: &Path) -> HashMap<String, Vec<String>> {
    let Ok(file) = File::open(path) else {
        return HashMap::new();
    };
    let mut prompts: HashMap<String, Vec<String>> = HashMap::new();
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
            .push(text.to_owned());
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
    fn clean_classifier_recovers_transformed_prompts_without_using_internal_users() {
        let event = |sequence, kind, turn: &str, text: &str| TranscriptEvent {
            sequence,
            timestamp: None,
            turn_id: Some(turn.to_owned()),
            kind,
            title: None,
            text: text.to_owned(),
            clean_text: None,
            include_in_clean: false,
        };
        let mut events = vec![
            event(0, EventKind::User, "internal", "internal context"),
            event(1, EventKind::User, "human-1", "expanded slash command"),
            event(2, EventKind::Answer, "human-1", "first answer"),
            event(3, EventKind::User, "human-2", "second prompt"),
            event(4, EventKind::Answer, "human-2", "second answer"),
        ];
        classify_clean_conversation(
            &mut events,
            &["/review".to_owned(), "second prompt".to_owned()],
        );

        let clean = events
            .iter()
            .filter(|event| event.include_in_clean)
            .map(|event| {
                event
                    .clean_text
                    .as_deref()
                    .unwrap_or(&event.text)
                    .to_owned()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            clean,
            vec!["/review", "first answer", "second prompt", "second answer"]
        );
    }
}
