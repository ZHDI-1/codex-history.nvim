use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use codex_history::{
    backend::{CLAUDE_BACKEND, HistoryBackend},
    backends::claude::ClaudeSource,
    export, machine,
    model::{EventKind, ReplyKind, SessionSummary, Transcript, TurnOutcome, ViewMode},
};
use serde_json::Value;

const PARENT: &str = "11111111-1111-4111-8111-111111111111";
const BRANCH: &str = "22222222-2222-4222-8222-222222222222";
const LEGACY: &str = "33333333-3333-4333-8333-333333333333";

fn fixture_home() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-home")
}

fn fixture_source() -> ClaudeSource {
    ClaudeSource {
        home: fixture_home(),
    }
}

fn assert_json_path(value: &Value, expected: &Path) {
    assert_eq!(value.as_str(), expected.to_str());
}

fn session(source: &ClaudeSource, id: &str) -> SessionSummary {
    source
        .scan()
        .unwrap()
        .workspaces
        .into_iter()
        .flat_map(|workspace| workspace.sessions)
        .find(|session| session.id == id)
        .unwrap_or_else(|| panic!("missing session {id}"))
}

fn transcript(id: &str) -> Transcript {
    let source = fixture_source();
    source.load_transcript(&session(&source, id)).unwrap()
}

fn clean_rows(transcript: &Transcript) -> Vec<(EventKind, Option<&str>, &str)> {
    transcript
        .visible_events(ViewMode::AnswersOnly)
        .map(|event| (event.kind, event.title.as_deref(), event.text.as_str()))
        .collect()
}

fn full_text(transcript: &Transcript) -> String {
    serde_json::to_string(&machine::transcript_value(transcript, ViewMode::Full)).unwrap()
}

#[test]
fn claude_catalog_reads_project_sessions_and_skips_subagent_directories() {
    let source = fixture_source();
    let catalog = source.scan().expect("scan Claude Code fixture");
    assert!(catalog.warnings.is_empty(), "{:?}", catalog.warnings);
    let paths = catalog
        .workspaces
        .iter()
        .map(|workspace| workspace.path.as_str())
        .collect::<Vec<_>>();
    assert_eq!(paths, vec!["/work/claude", "/work/legacy"]);

    let sessions = &catalog.workspaces[0].sessions;
    assert_eq!(
        sessions.len(),
        2,
        "subagents/ and tool-results/ are skipped"
    );
    // The branch sorts first: its start time is its first own record, not the
    // copied parent records.
    assert_eq!(sessions[0].id, BRANCH);
    assert_eq!(sessions[0].title(), "Branched session");
    assert_eq!(sessions[0].source, "branch");
    assert_eq!(sessions[1].id, PARENT);
    assert_eq!(
        sessions[1].title(),
        "Parser session",
        "custom-title wins over a later ai-title"
    );
    assert_eq!(sessions[1].source, "cli");
    assert_eq!(sessions[1].cli_version.as_deref(), Some("2.1.0"));
    assert_eq!(sessions[1].schema_version, None);
    let prompts = sessions[1]
        .prompts
        .iter()
        .map(|prompt| prompt.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        prompts,
        vec![
            "Plan the parser",
            "Read both files\n\n[1 image attached]",
            "Summarize instead",
            "Continue after compaction",
            "Run the tests in the background",
            "/review src",
            "Try once more",
        ]
    );

    let legacy = &catalog.workspaces[1].sessions[0];
    assert_eq!(legacy.id, LEGACY);
    assert_eq!(legacy.title(), "Legacy AI title");
    assert_eq!(legacy.cli_version.as_deref(), Some("1.0.0"));

    let value = machine::catalog(&source).expect("Claude Code machine catalog");
    assert_eq!(value["backend"], CLAUDE_BACKEND.id);
    assert_eq!(value["backend_label"], "Claude Code");
    assert_json_path(&value["claude_home"], &fixture_home());
    assert_json_path(
        &value["claude_projects_dir"],
        &fixture_home().join("projects"),
    );
    let serialized = value.to_string();
    for secret in ["SUBAGENT_SECRET", "TOOL_RESULTS_SECRET", "SIDECHAIN_SECRET"] {
        assert!(!serialized.contains(secret), "leaked {secret}");
    }
}

#[test]
fn claude_clean_view_covers_compaction_rewind_parallel_tools_and_turn_status() {
    let transcript = transcript(PARENT);
    assert_eq!(
        clean_rows(&transcript),
        vec![
            (EventKind::User, None, "Plan the parser"),
            (
                EventKind::Answer,
                Some("claude-fixture"),
                "Here is the plan."
            ),
            (
                EventKind::User,
                None,
                "Read both files\n\n[1 image attached]"
            ),
            (
                EventKind::Answer,
                Some("claude-fixture"),
                "Both files are read."
            ),
            (
                EventKind::System,
                Some("Rewound branch"),
                "1 rewound branch leaves the conversation here; full mode shows it.\n- Delete everything",
            ),
            (EventKind::User, None, "Summarize instead"),
            (
                EventKind::Commentary,
                Some("Partial assistant reply · claude-fixture"),
                "Summary before compaction",
            ),
            (
                EventKind::System,
                Some("Turn truncated"),
                "Latest response hit the output token limit.",
            ),
            (EventKind::User, None, "Continue after compaction"),
            (
                EventKind::Commentary,
                Some("Partial assistant reply · claude-fixture"),
                "Working on it",
            ),
            (
                EventKind::System,
                Some("Turn interrupted"),
                "Interrupted by the user."
            ),
            (EventKind::User, None, "Run the tests in the background"),
            (EventKind::Answer, Some("claude-fixture"), "Tests passed."),
            (EventKind::User, None, "/review src"),
            (EventKind::Answer, Some("claude-fixture"), "Review done."),
            (EventKind::User, None, "Try once more"),
            (
                EventKind::System,
                Some("Turn failed"),
                "Latest response failed: API Error: 529 overloaded",
            ),
        ]
    );

    let outcomes = transcript
        .turns
        .iter()
        .map(|turn| (turn.outcome, turn.reply_kind, turn.hidden_replies))
        .collect::<Vec<_>>();
    assert_eq!(
        outcomes,
        vec![
            (TurnOutcome::Completed, ReplyKind::Completed, 0),
            (TurnOutcome::Completed, ReplyKind::Completed, 1),
            (TurnOutcome::Truncated, ReplyKind::Partial, 0),
            (TurnOutcome::Aborted, ReplyKind::Partial, 0),
            (TurnOutcome::Completed, ReplyKind::Completed, 1),
            (TurnOutcome::Completed, ReplyKind::Completed, 0),
            (TurnOutcome::Error, ReplyKind::None, 0),
        ]
    );
    let diagnostics = &transcript.diagnostics;
    assert_eq!(diagnostics.compacted_windows, 1);
    assert_eq!(diagnostics.aborted_turns, 1);
    assert_eq!(diagnostics.rolled_back_turns, 1);
    assert_eq!(diagnostics.corrupt_ancestry, 0);
    assert_eq!(transcript.clean_answer_count(), 4);
    assert_eq!(
        transcript.answer_count(),
        6,
        "full stored answers include the rewound reply"
    );

    let clean = format!("{:?}", clean_rows(&transcript));
    for hidden in [
        "Reading both files.",
        "Deleted everything.",
        "Started the tests.",
        "Set model to Fixture",
        "task-notification",
        "META_EXPANSION_SECRET",
        "COMPACT_SUMMARY_TEXT",
        "THINKING_SECRET",
    ] {
        assert!(!clean.contains(hidden), "clean view shows {hidden}");
    }
}

#[test]
fn claude_full_view_marks_rewound_records_and_keeps_parallel_results_unmarked() {
    let transcript = transcript(PARENT);
    let find = |text: &str| {
        transcript
            .events
            .iter()
            .find(|event| event.text == text)
            .unwrap_or_else(|| panic!("missing full event {text}"))
    };
    assert_eq!(
        find("Delete everything").title.as_deref(),
        Some("Rewound branch")
    );
    assert_eq!(
        find("Deleted everything.").title.as_deref(),
        Some("Rewound branch · claude-fixture")
    );
    assert_eq!(find("contents of a.rs").title.as_deref(), Some("Read"));
    assert_eq!(find("contents of a.rs").kind, EventKind::ToolResult);
    assert_eq!(
        find("Reading both files.").kind,
        EventKind::Commentary,
        "text in a tool_use message is progress"
    );
    assert_eq!(
        find("[Request interrupted by user for tool use]").kind,
        EventKind::System
    );
    assert_eq!(find("/model").title.as_deref(), Some("Slash command"));
    assert_eq!(
        find("Also check lint").title.as_deref(),
        Some("Queued prompt")
    );
    assert_eq!(
        find("COMPACT_SUMMARY_TEXT").title.as_deref(),
        Some("Compaction summary")
    );
    assert_eq!(
        find("Conversation compacted (manual, 1200 tokens before)")
            .title
            .as_deref(),
        Some("Context compacted")
    );
    assert_eq!(find("API Error: 529 overloaded").kind, EventKind::System);

    let rewound = transcript
        .events
        .iter()
        .filter(|event| {
            event
                .title
                .as_deref()
                .is_some_and(|title| title.starts_with("Rewound branch"))
        })
        .count();
    assert_eq!(rewound, 2);

    let serialized = full_text(&transcript);
    for secret in [
        "THINKING_SECRET",
        "IMAGE_BASE64_SECRET",
        "RESULT_BASE64_SECRET",
    ] {
        assert!(!serialized.contains(secret), "full view leaked {secret}");
    }
    assert!(serialized.contains("[image: image/jpeg]"));
}

#[test]
fn claude_branch_continues_into_the_parent_file_without_duplicates() {
    let transcript = transcript(BRANCH);
    let prompts = transcript
        .turns
        .iter()
        .map(|turn| turn.prompts[0].text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        prompts,
        vec![
            "Plan the parser",
            "Read both files\n\n[1 image attached]",
            "Summarize instead",
            "Continue after compaction",
            "Run the tests in the background",
            "/review src",
            "Branch-only prompt",
        ]
    );
    assert_eq!(transcript.turns[2].outcome, TurnOutcome::Truncated);
    assert_eq!(transcript.turns[6].outcome, TurnOutcome::Completed);
    assert_eq!(transcript.diagnostics.corrupt_ancestry, 0);
    assert_eq!(transcript.diagnostics.compacted_windows, 1);
    assert!(
        clean_rows(&transcript)
            .iter()
            .any(|(_, title, _)| *title == Some("Rewound branch")),
        "a rewind inside the parent file still shows at its fork point"
    );

    // Records the branch copied (and the preserved compaction tail it moved)
    // appear once; the parent's own continuation after the branch point does
    // not appear at all.
    for text in [
        "Plan the parser",
        "Summary before compaction",
        "AWAY_SUMMARY_TEXT",
        "Continue after compaction",
        "Review done.",
        "Delete everything",
    ] {
        let count = transcript
            .events
            .iter()
            .filter(|event| event.text == text)
            .count();
        assert_eq!(count, 1, "{text} appears {count} times in full mode");
    }
    let serialized = full_text(&transcript);
    assert!(!serialized.contains("Try once more"));
    assert!(!serialized.contains("API Error"));
    assert_eq!(
        transcript.events.last().map(|event| event.text.as_str()),
        Some("Branch answer")
    );
}

#[test]
fn claude_legacy_session_ignores_sidechains_and_counts_malformed_lines() {
    let transcript = transcript(LEGACY);
    assert_eq!(transcript.malformed_lines, 1);
    assert_eq!(transcript.turns.len(), 1);
    assert_eq!(transcript.turns[0].outcome, TurnOutcome::Completed);
    assert_eq!(
        clean_rows(&transcript),
        vec![
            (EventKind::User, None, "Legacy question"),
            (EventKind::Answer, Some("claude-fixture"), "Legacy answer"),
        ]
    );
    assert!(!full_text(&transcript).contains("SIDECHAIN_SECRET"));
}

#[test]
fn claude_search_and_export_use_the_clean_view() {
    let source = fixture_source();
    let search = machine::search(&source, ViewMode::AnswersOnly).expect("Claude Code search");
    let candidates = search["candidates"].as_array().unwrap();
    let expected = [PARENT, BRANCH, LEGACY]
        .iter()
        .map(|id| transcript(id).clean_events.len())
        .sum::<usize>();
    assert_eq!(candidates.len(), expected);
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate["title"] == "Rewound branch")
    );

    let transcript = transcript(PARENT);
    let directory = tempfile::tempdir().unwrap();
    let path = export::export_answers(&transcript, directory.path()).unwrap();
    assert!(
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("claude-claude-")
    );
    let markdown = fs::read_to_string(path).unwrap();
    assert!(markdown.starts_with("# Claude Code session: Parser session"));
    assert!(markdown.contains("### Assistant\n\nBoth files are read."));
    assert!(markdown.contains("### Assistant · Partial output\n\nWorking on it"));
    assert!(markdown.contains("Interrupted by the user."));
    assert!(!markdown.contains("Deleted everything."));
}

fn run_claude_catalog(args: &[&str], environment: &[(&str, &Path)]) -> Value {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codex-history"));
    command
        .args(["--backend", "claude"])
        .args(args)
        .arg("catalog")
        .env_remove("CLAUDE_CONFIG_DIR");
    for (name, value) in environment {
        command.env(name, value);
    }
    let output = command
        .output()
        .expect("run Claude Code catalog subprocess");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("catalog JSON")
}

#[test]
fn claude_home_precedence_is_flag_then_env_then_home_directory() {
    let directory = tempfile::tempdir().unwrap();
    let flag_home = directory.path().join("flag");
    let env_home = directory.path().join("env");
    let user_home = directory.path().join("user");

    let explicit = run_claude_catalog(
        &["--claude-home", flag_home.to_str().unwrap()],
        &[("CLAUDE_CONFIG_DIR", &env_home), ("HOME", &user_home)],
    );
    assert_json_path(&explicit["claude_home"], &flag_home);
    assert_json_path(
        &explicit["claude_projects_dir"],
        &flag_home.join("projects"),
    );

    let from_env = run_claude_catalog(
        &[],
        &[("CLAUDE_CONFIG_DIR", &env_home), ("HOME", &user_home)],
    );
    assert_json_path(&from_env["claude_home"], &env_home);

    let fallback = run_claude_catalog(&[], &[("HOME", &user_home)]);
    assert_json_path(&fallback["claude_home"], &user_home.join(".claude"));
    assert!(
        fallback["warnings"][0]
            .as_str()
            .unwrap()
            .contains("does not exist")
    );

    let fixture = run_claude_catalog(&["--claude-home", fixture_home().to_str().unwrap()], &[]);
    assert_eq!(fixture["workspaces"].as_array().unwrap().len(), 2);
}

#[test]
fn claude_is_registered_after_codex_and_pi() {
    let backends = machine::backends(&codex_history::backend::builtin_backends());
    let ids = backends["backends"]
        .as_array()
        .unwrap()
        .iter()
        .map(|backend| backend["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["codex", "pi", "claude"]);
    assert_eq!(backends["backends"][2]["label"], "Claude Code");
}
