use std::path::PathBuf;

use codex_history::{
    export, machine,
    model::{EventKind, ViewMode},
    store::{self, CodexSource},
};

fn fixture_home() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex-home")
}

#[test]
fn machine_protocol_exposes_catalog_and_clean_transcript() {
    let source = CodexSource {
        home: fixture_home(),
        include_archived: true,
    };
    let catalog = machine::catalog(&source).expect("machine catalog");
    assert_eq!(catalog["protocol_version"], 1);
    assert_eq!(
        catalog["workspaces"][0]["sessions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let transcript = machine::transcript(
        &source,
        "11111111-1111-4111-8111-111111111111",
        ViewMode::AnswersOnly,
    )
    .expect("machine transcript");
    assert_eq!(transcript["mode"], "answers");
    assert_eq!(transcript["turn_count"], 3);
    assert_eq!(transcript["events"].as_array().unwrap().len(), 7);
    assert_eq!(transcript["diagnostics"]["rollout_user_message_count"], 3);
    assert_eq!(transcript["diagnostics"]["duplicate_indexed_prompts"], 1);
    assert_eq!(transcript["diagnostics"]["aborted_turns"], 1);
    assert_eq!(transcript["diagnostics"]["rolled_back_turns"], 1);
    assert_eq!(transcript["diagnostics"]["compacted_windows"], 1);
    let kinds = transcript["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(kinds.iter().filter(|kind| **kind == "user").count(), 3);
    assert!(kinds.contains(&"commentary"));
    assert!(kinds.contains(&"system"));
}

#[test]
fn machine_protocol_exposes_global_clean_search_candidates() {
    let source = CodexSource {
        home: fixture_home(),
        include_archived: true,
    };
    let search = machine::search(&source, ViewMode::AnswersOnly).expect("global search");
    assert_eq!(search["protocol_version"], 1);
    assert_eq!(search["mode"], "answers");
    assert!(search["warnings"].as_array().unwrap().is_empty());
    assert_eq!(search["candidates"].as_array().unwrap().len(), 9);
    assert!(
        search["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|candidate| candidate["text"] == "I found a partial lead."
                && candidate["session_id"] == "11111111-1111-4111-8111-111111111111")
    );
    assert!(
        search["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .all(|candidate| candidate["kind"] != "tool_call")
    );
}

#[test]
fn scans_workspace_and_loads_both_transcript_views() {
    let source = CodexSource {
        home: fixture_home(),
        include_archived: true,
    };
    let catalog = store::scan(&source).expect("scan fixture");
    assert!(catalog.warnings.is_empty());
    assert_eq!(catalog.workspaces.len(), 1);
    assert_eq!(catalog.workspaces[0].path, "/work/demo");
    assert_eq!(catalog.workspaces[0].sessions.len(), 2);
    let primary = catalog.workspaces[0]
        .sessions
        .iter()
        .find(|session| session.id == "11111111-1111-4111-8111-111111111111")
        .expect("primary session");
    assert_eq!(primary.title(), "Build the demo, please.");
    let subagent = catalog.workspaces[0]
        .sessions
        .iter()
        .find(|session| session.id == "22222222-2222-4222-8222-222222222222")
        .expect("subagent session");
    assert_eq!(subagent.title(), "Subagent · /root/reviewer");
    assert!(subagent.prompts.is_empty());

    let transcript = store::load_transcript(primary).expect("load fixture");
    assert_eq!(transcript.malformed_lines, 1);
    assert!(
        transcript
            .events
            .iter()
            .any(|event| event.kind == EventKind::ToolCall)
    );
    assert_eq!(transcript.answer_count(), 2);

    let clean = transcript
        .visible_events(ViewMode::AnswersOnly)
        .map(|event| event.displayed_text(ViewMode::AnswersOnly))
        .collect::<Vec<_>>();
    assert_eq!(
        clean,
        vec![
            "Build the demo, please.",
            "The demo is ready.",
            "Now document it.",
            "Documentation added.",
            "Keep checking from my phone.",
            "I found a partial lead.",
            "Codex rolled this turn back. Its messages remain visible because the rollout log is append-only."
        ]
    );
    assert!(!clean.contains(&"internal delegated prompt"));
    assert_eq!(transcript.turns.len(), 3);
    assert_eq!(transcript.diagnostics.indexed_prompt_count, 4);
    assert_eq!(transcript.diagnostics.rollout_user_message_count, 3);
    assert_eq!(transcript.diagnostics.duplicate_indexed_prompts, 1);
    assert_eq!(transcript.diagnostics.recovered_indexed_prompts, 0);
    assert_eq!(transcript.diagnostics.aborted_turns, 1);
    assert_eq!(transcript.diagnostics.rolled_back_turns, 1);
    assert_eq!(transcript.diagnostics.compacted_windows, 1);
    assert_eq!(
        transcript
            .events
            .iter()
            .filter(|event| event.text == "The demo is ready.")
            .count(),
        1,
        "event_msg and response_item copies should be deduplicated"
    );
}

#[test]
fn exports_without_overwriting_existing_history() {
    let source = CodexSource {
        home: fixture_home(),
        include_archived: true,
    };
    let catalog = store::scan(&source).expect("scan fixture");
    let primary = catalog.workspaces[0]
        .sessions
        .iter()
        .find(|session| session.id == "11111111-1111-4111-8111-111111111111")
        .expect("primary session");
    let transcript = store::load_transcript(primary).expect("load fixture");
    let directory = tempfile::tempdir().expect("temp directory");
    let first = export::export_answers(&transcript, directory.path()).expect("first export");
    let second = export::export_answers(&transcript, directory.path()).expect("second export");
    assert_ne!(first, second);

    let markdown = std::fs::read_to_string(first).expect("read export");
    assert!(markdown.contains("Build the demo, please."));
    assert!(markdown.contains("The demo is ready."));
    assert!(markdown.contains("Keep checking from my phone."));
    assert!(markdown.contains("I found a partial lead."));
    assert!(markdown.contains("rolled this turn back"));
    assert!(!markdown.contains("cargo test"));
    assert!(!markdown.contains("internal delegated prompt"));
}
