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
    assert_eq!(transcript["events"].as_array().unwrap().len(), 4);
    assert!(
        transcript["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| matches!(event["kind"].as_str(), Some("user" | "answer")))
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
            "Documentation added."
        ]
    );
    assert!(!clean.contains(&"internal delegated prompt"));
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
    assert!(!markdown.contains("cargo test"));
    assert!(!markdown.contains("internal delegated prompt"));
}
