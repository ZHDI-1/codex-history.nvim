use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::Result;
use codex_history::{
    backend::{BackendDescriptor, BackendMetadata, HistoryBackend, PI_BACKEND},
    backends::pi::PiSource,
    export, machine,
    model::{
        EventKind, IndexedPrompt, ReplyKind, SessionSummary, Transcript, TranscriptDiagnostics,
        TranscriptEvent, TurnOutcome, ViewMode,
    },
    store::{self, ScanResult},
};
use serde_json::{Value, json};

fn fixture_sessions() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pi-sessions")
}

fn assert_json_path(value: &Value, expected: &Path) {
    assert_eq!(value.as_str(), expected.to_str());
}

fn fixture_source() -> PiSource {
    PiSource {
        home: PathBuf::from("/synthetic/pi-agent"),
        sessions_dir: fixture_sessions(),
    }
}

#[test]
fn pi_catalog_groups_nested_sessions_and_uses_name_and_schema_metadata() {
    let source = fixture_source();
    let catalog = source.scan().expect("scan Pi fixture");
    assert!(catalog.warnings.is_empty());
    assert_eq!(catalog.workspaces.len(), 1);
    assert_eq!(catalog.workspaces[0].path, "/work/pi");
    assert_eq!(catalog.workspaces[0].sessions.len(), 1);

    let session = &catalog.workspaces[0].sessions[0];
    assert_eq!(session.id, "pi-session");
    assert_eq!(session.title(), "Named Pi session");
    assert_eq!(session.name.as_deref(), Some("Named Pi session"));
    assert_eq!(session.schema_version, Some(3));
    assert_eq!(session.cli_version, None);
    assert_eq!(session.prompts.len(), 3);
    assert_eq!(session.prompts[0].text, "Question one");
    assert_eq!(
        session.prompts[1].text,
        "Second prompt\n\n[2 images attached]"
    );
    assert_eq!(session.prompts[2].text, "[Empty user message]");
    assert!(
        session
            .prompts
            .iter()
            .all(|prompt| prompt.text != "Sibling prompt")
    );

    let value = machine::catalog(&source).expect("Pi machine catalog");
    assert_eq!(value["backend"], "pi");
    assert_eq!(value["backend_label"], "Pi");
    assert_eq!(value["pi_home"], "/synthetic/pi-agent");
    assert_json_path(&value["pi_sessions_dir"], &fixture_sessions());
    assert_eq!(value["workspaces"][0]["sessions"][0]["schema_version"], 3);
}

#[test]
fn pi_full_history_renders_stored_semantics_without_embedded_image_data() {
    let source = fixture_source();
    let session = &source.scan().unwrap().workspaces[0].sessions[0];
    let transcript = source.load_transcript(session).expect("load Pi transcript");
    let full = machine::transcript_value(&transcript, ViewMode::Full);
    let serialized = serde_json::to_string(&full).unwrap();

    for expected in [
        "Readable thought",
        "Progress only",
        "Final answer one",
        "Sibling prompt",
        "Sibling answer",
        "Visible extension context",
        "Compaction summary text",
        "Branch summary text",
        "Tool result text",
        "fixture output",
        "Pi selected openai-codex/gpt-5.",
        "Pi selected high thinking.",
    ] {
        assert!(
            serialized.contains(expected),
            "missing full event: {expected}"
        );
    }
    for forbidden in [
        "USER_BASE64_ONE",
        "USER_BASE64_TWO",
        "RESULT_BASE64_SECRET",
        "CUSTOM_BASE64_SECRET",
        "RETAINED_DUPLICATE_PROMPT",
        "RETAINED_DUPLICATE_REPLY",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "leaked or duplicated: {forbidden}"
        );
    }
    for kind in [
        EventKind::User,
        EventKind::Answer,
        EventKind::Commentary,
        EventKind::Reasoning,
        EventKind::ToolCall,
        EventKind::ToolResult,
        EventKind::Custom,
        EventKind::System,
    ] {
        assert!(transcript.events.iter().any(|event| event.kind == kind));
    }
}

#[test]
fn pi_clean_search_and_export_share_latest_leaf_reply_semantics() {
    let source = fixture_source();
    let session = &source.scan().unwrap().workspaces[0].sessions[0];
    let transcript = source.load_transcript(session).expect("load Pi transcript");
    assert_eq!(transcript.turns.len(), 3);
    assert_eq!(transcript.answer_count(), 3, "full stored-answer metric");
    assert_eq!(transcript.clean_answer_count(), 1);
    assert_eq!(transcript.diagnostics.compacted_windows, 1);

    assert_eq!(transcript.turns[0].outcome, TurnOutcome::Completed);
    assert_eq!(transcript.turns[0].reply_kind, ReplyKind::Completed);
    assert_eq!(transcript.turns[1].outcome, TurnOutcome::Incomplete);
    assert_eq!(transcript.turns[1].reply_kind, ReplyKind::Previous);
    assert_eq!(transcript.turns[1].hidden_replies, 1);
    assert_eq!(transcript.turns[2].outcome, TurnOutcome::Waiting);

    let clean = transcript
        .visible_events(ViewMode::AnswersOnly)
        .map(|event| (event.kind, event.title.as_deref(), event.text.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        clean,
        vec![
            (EventKind::User, None, "Question one"),
            (
                EventKind::Answer,
                Some("openai-codex/gpt-5"),
                "Final answer one"
            ),
            (
                EventKind::User,
                None,
                "Second prompt\n\n[2 images attached]"
            ),
            (
                EventKind::Commentary,
                Some("Earlier assistant reply · k3/untagged"),
                "Earlier completed reply",
            ),
            (
                EventKind::System,
                Some("Turn incomplete"),
                "No completed reply at this point.",
            ),
            (EventKind::User, None, "[Empty user message]"),
            (
                EventKind::System,
                Some("Waiting for assistant"),
                "No assistant reply recorded.",
            ),
        ]
    );
    let clean_debug = format!("{clean:?}");
    for excluded in [
        "Progress only",
        "Continuing with a tool",
        "Sibling prompt",
        "Sibling answer",
        "RETAINED_DUPLICATE",
    ] {
        assert!(!clean_debug.contains(excluded));
    }

    let search = machine::search(&source, ViewMode::AnswersOnly).expect("Pi clean search");
    let candidates = search["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), clean.len());
    let earlier = candidates
        .iter()
        .find(|candidate| candidate["text"] == "Earlier completed reply")
        .expect("earlier reply search candidate");
    assert_eq!(earlier["kind"], "commentary");
    assert!(
        earlier["title"]
            .as_str()
            .unwrap()
            .starts_with("Earlier assistant reply")
    );

    let directory = tempfile::tempdir().unwrap();
    let first = export::export_answers(&transcript, directory.path()).unwrap();
    let second = export::export_answers(&transcript, directory.path()).unwrap();
    assert_ne!(first, second);
    assert!(
        first
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("pi-pi-")
    );
    let markdown = fs::read_to_string(first).unwrap();
    assert!(markdown.starts_with("# Pi session: Named Pi session"));
    assert!(markdown.contains("### Assistant\n\nFinal answer one"));
    assert!(markdown.contains("### Assistant · Earlier reply\n\nEarlier completed reply"));
    assert!(markdown.contains("No completed reply at this point."));
    assert!(markdown.contains("No assistant reply recorded."));
    assert!(!markdown.contains("Progress only"));
    assert!(!markdown.contains("Continuing with a tool"));
    assert!(!markdown.contains("Sibling answer"));
}

fn write_session(path: &Path, lines: &[Value]) {
    let contents = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(path, format!("{contents}\nnot valid json\n")).unwrap();
}

#[test]
fn pi_legacy_and_corrupt_files_are_bounded_and_diagnostic() {
    let directory = tempfile::tempdir().unwrap();
    let legacy = directory.path().join("legacy.jsonl");
    write_session(
        &legacy,
        &[
            json!({"type":"session", "id":"legacy", "timestamp":"2020-01-01T00:00:00Z", "cwd":"/legacy"}),
            json!({"type":"message", "message":{"role":"user", "content":"Legacy prompt"}}),
            json!({"type":"message", "message":{"role":"assistant", "provider":"old", "model":"old", "content":[{"type":"text", "text":"Legacy answer"}]}}),
            json!({"type":"session_info", "name":"Old name"}),
            json!({"type":"session_info", "name":""}),
        ],
    );
    let corrupt = directory.path().join("corrupt.jsonl");
    write_session(
        &corrupt,
        &[
            json!({"type":"session", "version":3, "id":"corrupt", "timestamp":"2020-01-02T00:00:00Z", "cwd":"/corrupt"}),
            json!({"type":"message", "id":"u", "parentId":"a", "timestamp":"2020-01-02T00:00:01Z", "message":{"role":"user", "content":"Cycle prompt"}}),
            json!({"type":"message", "id":"a", "parentId":"u", "timestamp":"2020-01-02T00:00:02Z", "message":{"role":"assistant", "stopReason":"stop", "content":[{"type":"text", "text":"Cycle answer"}]}}),
        ],
    );
    let missing = directory.path().join("missing-parent.jsonl");
    write_session(
        &missing,
        &[
            json!({"type":"session", "version":3, "id":"missing", "timestamp":"2020-01-03T00:00:00Z", "cwd":"/missing"}),
            json!({"type":"message", "id":"leaf", "parentId":"not-there", "timestamp":"2020-01-03T00:00:01Z", "message":{"role":"user", "content":"Still visible"}}),
        ],
    );

    let source = PiSource {
        home: directory.path().join("agent"),
        sessions_dir: directory.path().to_path_buf(),
    };
    let scan = source.scan().unwrap();
    assert!(scan.warnings.is_empty());
    let sessions = scan
        .workspaces
        .iter()
        .flat_map(|workspace| &workspace.sessions)
        .collect::<Vec<_>>();
    assert_eq!(sessions.len(), 3);

    let legacy_summary = sessions
        .iter()
        .find(|session| session.id == "legacy")
        .unwrap();
    assert_eq!(legacy_summary.schema_version, Some(1));
    assert_eq!(legacy_summary.name, None, "latest empty name clears title");
    assert_eq!(legacy_summary.title(), "Legacy prompt");
    let legacy_transcript = source.load_transcript(legacy_summary).unwrap();
    assert_eq!(legacy_transcript.turns[0].reply_kind, ReplyKind::Completed);
    assert_eq!(legacy_transcript.malformed_lines, 1);

    let corrupt_summary = sessions
        .iter()
        .find(|session| session.id == "corrupt")
        .unwrap();
    let corrupt_transcript = source.load_transcript(corrupt_summary).unwrap();
    assert_eq!(corrupt_transcript.diagnostics.corrupt_ancestry, 1);
    assert_eq!(corrupt_transcript.turns.len(), 1);

    let missing_summary = sessions
        .iter()
        .find(|session| session.id == "missing")
        .unwrap();
    let missing_transcript = source.load_transcript(missing_summary).unwrap();
    assert_eq!(missing_transcript.diagnostics.corrupt_ancestry, 1);
    assert_eq!(missing_transcript.turns[0].outcome, TurnOutcome::Waiting);
}

fn run_pi_catalog(args: &[&str], environment: &[(&str, &Path)]) -> Value {
    let binary = env!("CARGO_BIN_EXE_codex-history");
    let mut command = Command::new(binary);
    command
        .args(["--backend", "pi"])
        .args(args)
        .arg("catalog")
        .env_remove("PI_CODING_AGENT_DIR")
        .env_remove("PI_CODING_AGENT_SESSION_DIR");
    for (name, value) in environment {
        command.env(name, value);
    }
    let output = command.output().expect("run Pi catalog subprocess");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("catalog JSON")
}

#[test]
fn pi_directory_precedence_is_isolated_in_subprocesses() {
    let directory = tempfile::tempdir().unwrap();
    let explicit_home = directory.path().join("explicit-home");
    let explicit_sessions = directory.path().join("explicit-sessions");
    let env_home = directory.path().join("env-home");
    let env_sessions = directory.path().join("env-sessions");

    let explicit = run_pi_catalog(
        &[
            "--pi-home",
            explicit_home.to_str().unwrap(),
            "--pi-sessions-dir",
            explicit_sessions.to_str().unwrap(),
        ],
        &[
            ("PI_CODING_AGENT_DIR", &env_home),
            ("PI_CODING_AGENT_SESSION_DIR", &env_sessions),
        ],
    );
    assert_json_path(&explicit["pi_home"], &explicit_home);
    assert_json_path(&explicit["pi_sessions_dir"], &explicit_sessions);

    let env_session_wins = run_pi_catalog(
        &["--pi-home", explicit_home.to_str().unwrap()],
        &[("PI_CODING_AGENT_SESSION_DIR", &env_sessions)],
    );
    assert_json_path(&env_session_wins["pi_home"], &explicit_home);
    assert_json_path(&env_session_wins["pi_sessions_dir"], &env_sessions);

    let env_home_fallback = run_pi_catalog(&[], &[("PI_CODING_AGENT_DIR", &env_home)]);
    assert_json_path(&env_home_fallback["pi_home"], &env_home);
    assert_json_path(
        &env_home_fallback["pi_sessions_dir"],
        &env_home.join("sessions"),
    );
}

#[derive(Debug)]
struct SyntheticBackend {
    summary: SessionSummary,
}

const SYNTHETIC: BackendDescriptor = BackendDescriptor {
    id: "synthetic",
    label: "Synthetic",
    description: "Test backend",
};

impl HistoryBackend for SyntheticBackend {
    fn metadata(&self) -> BackendMetadata {
        BackendMetadata {
            descriptor: SYNTHETIC,
            root: PathBuf::from("/synthetic/root"),
            root_label: "Synthetic root",
            path_fields: BTreeMap::new(),
        }
    }

    fn scan(&self) -> Result<ScanResult> {
        Ok(ScanResult {
            workspaces: store::group_sessions(vec![self.summary.clone()]),
            warnings: Vec::new(),
        })
    }

    fn load_transcript(&self, session: &SessionSummary) -> Result<Transcript> {
        let event = TranscriptEvent {
            sequence: 0,
            timestamp: None,
            turn_id: Some("turn".to_owned()),
            kind: EventKind::Answer,
            title: Some("Synthetic reply".to_owned()),
            text: "generic backend text".to_owned(),
            clean_text: None,
        };
        Ok(Transcript {
            session: session.clone(),
            events: vec![event.clone()],
            clean_events: vec![event],
            turns: Vec::new(),
            diagnostics: TranscriptDiagnostics::default(),
            malformed_lines: 0,
        })
    }
}

#[test]
fn machine_catalog_transcript_and_search_are_backend_neutral() {
    let backend = SyntheticBackend {
        summary: SessionSummary {
            id: "synthetic-session".to_owned(),
            path: PathBuf::from("synthetic.jsonl"),
            workspace: "/synthetic/workspace".to_owned(),
            created_at_ms: 1,
            backend: "synthetic".to_owned(),
            backend_label: "Synthetic".to_owned(),
            name: Some("Synthetic title".to_owned()),
            source: "test".to_owned(),
            cli_version: None,
            schema_version: Some(99),
            agent_path: None,
            archived: false,
            size_bytes: 1,
            prompts: vec![IndexedPrompt {
                timestamp_secs: None,
                text: "synthetic prompt".to_owned(),
            }],
        },
    };
    let catalog = machine::catalog(&backend).unwrap();
    assert_eq!(catalog["backend"], "synthetic");
    assert_eq!(
        catalog["workspaces"][0]["sessions"][0]["title"],
        "Synthetic title"
    );
    let transcript =
        machine::transcript(&backend, "synthetic-session", ViewMode::AnswersOnly).unwrap();
    assert_eq!(transcript["events"][0]["text"], "generic backend text");
    let search = machine::search(&backend, ViewMode::AnswersOnly).unwrap();
    assert_eq!(search["candidates"][0]["backend"], "synthetic");
    assert_eq!(search["candidates"][0]["text"], "generic backend text");
}

#[test]
fn builtin_registry_and_noninteractive_default_remain_compatible() {
    let backends = machine::backends(&codex_history::backend::builtin_backends());
    assert_eq!(backends["backends"][0]["id"], "codex");
    assert_eq!(backends["backends"][1]["id"], PI_BACKEND.id);

    let output = Command::new(env!("CARGO_BIN_EXE_codex-history"))
        .args([
            "--codex-home",
            fixture_sessions()
                .parent()
                .unwrap()
                .join("codex-home")
                .to_str()
                .unwrap(),
            "catalog",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["backend"], "codex");
}
