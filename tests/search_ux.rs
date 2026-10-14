use std::path::PathBuf;

use codex_history::{
    app::{App, AppAction, FuzzyTarget},
    machine,
    model::{EventKind, TranscriptEvent, ViewMode},
    search,
    store::{self, CodexSource},
};

fn fixture() -> codex_history::model::Transcript {
    let source = CodexSource {
        home: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex-home"),
        include_archived: true,
    };
    let catalog = store::scan(&source).unwrap();
    let session = &catalog.workspaces[0].sessions[0];
    let mut transcript = store::load_transcript(session).unwrap();
    let event = |kind, text: String| TranscriptEvent {
        sequence: 0,
        timestamp: None,
        turn_id: None,
        kind,
        title: None,
        text,
        clean_text: None,
    };
    let lines = (0..40)
        .map(|index| match index {
            18 => String::new(),
            20 => format!(
                "{} needle 中文 \\path $(not-a-command)",
                "long line ".repeat(30)
            ),
            _ => format!("source line {index}"),
        })
        .collect::<Vec<_>>()
        .join("\r\n");
    let before = event(EventKind::User, "Previous question".into());
    let answer = event(EventKind::Answer, lines);
    let after = event(EventKind::User, "Follow-up question".into());
    transcript.clean_events = vec![before.clone(), answer.clone(), after.clone()];
    transcript.events = vec![
        before,
        event(EventKind::ToolCall, "HIDDEN TOOL".into()),
        answer,
        after,
    ];
    transcript
}

#[test]
fn metadata_leads_hits_and_shared_preview_keeps_the_entire_visible_transcript() {
    let transcript = fixture();
    let candidates = search::event_candidates(&transcript, ViewMode::AnswersOnly);
    assert_eq!(candidates.len(), 3);
    let hits = search::line_hits(&candidates[1]);
    assert_eq!(hits.len(), 39); // Blank lines are not results; offsets are retained.
    let hit = hits.iter().find(|hit| hit.line_index == 20).unwrap();
    assert!(hit.display.contains("needle 中文"));
    assert!(hit.display.contains("L21"));
    assert!(!hit.display.contains("source line 0"));
    let metadata = hit.display.split_once('│').unwrap().0;
    assert!(metadata.contains(&transcript.session.workspace));
    assert!(metadata.contains("M2:L21"));
    assert!(!metadata.contains("needle"));
    let preview = hit.preview.lines.join("\n");
    assert!(preview.contains("Previous question"));
    assert!(preview.contains("Follow-up question"));
    assert!(preview.contains("source line 19"));
    assert!(preview.contains("source line 21"));
    assert!(preview.contains("source line 0"));
    assert!(preview.contains("source line 39"));
    assert!(!preview.contains("HIDDEN TOOL"));
    assert!(hit.preview.lines[hit.preview_line - 1].contains("needle"));
    assert!(std::sync::Arc::ptr_eq(&hits[0].preview, &hit.preview));
    assert!(std::sync::Arc::ptr_eq(&candidates[0].preview, &hit.preview));
    assert!(candidates[0].context_before.is_empty());
    assert!(candidates[2].context_after.is_empty());

    let full = search::event_candidates(&transcript, ViewMode::Full);
    assert!(full[2].context_before.join("\n").contains("HIDDEN TOOL"));
    assert!(full[2].preview.lines.join("\n").contains("HIDDEN TOOL"));
}

#[test]
fn selection_jumps_to_original_line_after_wrapping_loading_and_resizing() {
    let transcript = fixture();
    let catalog = store::group_sessions(vec![transcript.session.clone()]);
    let mut app = App::new(catalog, PathBuf::new(), ViewMode::AnswersOnly);
    app.viewport_height = 12;
    app.open_transcript(transcript.clone());
    app.ensure_rendered(40);
    let request = app.fuzzy_request();
    let hit = request
        .candidates
        .iter()
        .find(|candidate| candidate.display.contains("needle"))
        .unwrap();
    assert_eq!(
        hit.target,
        FuzzyTarget::TranscriptLine {
            event_index: 1,
            line_index: 20
        }
    );
    app.apply_fuzzy_selection(hit.target.clone());
    assert_eq!(
        app.rendered.lines[app.search_match.unwrap()].source,
        Some((1, 20))
    );
    app.ensure_rendered(72);
    assert_eq!(
        app.rendered.lines[app.search_match.unwrap()].source,
        Some((1, 20))
    );

    let candidates = search::event_candidates(&transcript, ViewMode::AnswersOnly);
    let global = app.global_fuzzy_request(&candidates);
    let hit = global
        .candidates
        .iter()
        .find(|candidate| candidate.display.contains("needle"))
        .unwrap();
    let AppAction::LoadSessionLine(session, event_index, line_index) =
        app.apply_fuzzy_selection(hit.target.clone())
    else {
        panic!("global hit must load its session at the source line");
    };
    assert_eq!(session.id, transcript.session.id);
    app.open_transcript_line(transcript, event_index, line_index);
    app.ensure_rendered(35);
    assert_eq!(
        app.rendered.lines[app.search_match.unwrap()].source,
        Some((1, 20))
    );
}

#[test]
fn event_protocol_keeps_candidates_and_adds_context_without_crossing_sessions() {
    let source = CodexSource {
        home: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex-home"),
        include_archived: true,
    };
    let data = machine::search(&source, ViewMode::AnswersOnly).unwrap();
    let candidates = data["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 9);
    for candidate in candidates {
        assert!(candidate["context_before"].is_array());
        assert!(candidate["context_after"].is_array());
        if candidate["event_index"] == 0 {
            assert!(candidate["context_before"].as_array().unwrap().is_empty());
        }
    }
    assert_eq!(
        search::plain_line("hello\x1b[2J\tworld\0"),
        "hello [2J world "
    );
}
