use std::{
    fs::{self, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

use crate::model::{EventKind, Transcript};

pub fn export_answers(transcript: &Transcript, directory: &Path) -> Result<PathBuf> {
    fs::create_dir_all(directory)
        .with_context(|| format!("create export directory {}", directory.display()))?;
    let base = export_basename(transcript);

    for suffix in 1..=10_000 {
        let name = if suffix == 1 {
            format!("{base}.md")
        } else {
            format!("{base}-{suffix}.md")
        };
        let path = directory.join(name);
        let file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).with_context(|| format!("create {}", path.display())),
        };
        let mut writer = BufWriter::new(file);
        let markdown = render_markdown(transcript);
        if let Err(error) = writer
            .write_all(markdown.as_bytes())
            .and_then(|_| writer.flush())
        {
            let _ = fs::remove_file(&path);
            return Err(error).with_context(|| format!("write {}", path.display()));
        }
        return Ok(path);
    }

    anyhow::bail!("could not choose a unique export filename")
}

pub fn render_markdown(transcript: &Transcript) -> String {
    let session = &transcript.session;
    let mut output = String::new();
    output.push_str("# Codex session: ");
    output.push_str(&session.title());
    output.push_str("\n\n");
    output.push_str(&format!(
        "- **Workspace:** `{}`\n",
        escape_inline_code(&session.workspace)
    ));
    output.push_str(&format!("- **Started:** {}\n", session.timestamp_label()));
    output.push_str(&format!(
        "- **Session ID:** `{}`\n",
        escape_inline_code(&session.id)
    ));
    output.push_str("- **View:** User prompts and final assistant answers only\n\n");

    let mut turn = 0;
    let mut has_open_turn = false;
    let mut open_turn_has_answer = false;

    for event in &transcript.events {
        match event.kind {
            EventKind::User if event.include_in_clean => {
                if has_open_turn && !open_turn_has_answer {
                    output.push_str("_No final answer was recorded for this turn._\n\n");
                }
                turn += 1;
                has_open_turn = true;
                open_turn_has_answer = false;
                output.push_str(&format!("---\n\n## Turn {turn}\n\n### User\n\n"));
                output.push_str(event.clean_text.as_deref().expect("checked above").trim());
                output.push_str("\n\n");
            }
            EventKind::Answer if event.include_in_clean => {
                if !has_open_turn {
                    turn += 1;
                    has_open_turn = true;
                    output.push_str(&format!("---\n\n## Turn {turn}\n\n"));
                }
                if !open_turn_has_answer {
                    output.push_str("### Assistant\n\n");
                } else {
                    output.push_str("\n\n");
                }
                output.push_str(event.text.trim());
                output.push_str("\n\n");
                open_turn_has_answer = true;
            }
            _ => {}
        }
    }

    if has_open_turn && !open_turn_has_answer {
        output.push_str("_No final answer was recorded for this turn._\n\n");
    }
    if turn == 0 {
        output.push_str("_No user prompts or final answers were found in this session._\n");
    }
    output
}

fn export_basename(transcript: &Transcript) -> String {
    let workspace = transcript
        .session
        .workspace
        .rsplit('/')
        .next()
        .unwrap_or("workspace");
    let slug = slug(workspace);
    let date =
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(transcript.session.created_at_ms)
            .map(|time| time.format("%Y%m%d-%H%M").to_string())
            .unwrap_or_else(|| "unknown-date".to_owned());
    format!("codex-{slug}-{date}-{}", transcript.session.short_id())
}

fn slug(value: &str) -> String {
    let mut output = String::new();
    let mut separator = false;
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            output.push(ch.to_ascii_lowercase());
            separator = false;
        } else if !separator && !output.is_empty() {
            output.push('-');
            separator = true;
        }
    }
    while output.ends_with('-') {
        output.pop();
    }
    if output.is_empty() {
        "workspace".to_owned()
    } else {
        output
    }
}

fn escape_inline_code(value: &str) -> String {
    value.replace('`', "\\`")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SessionSummary, TranscriptEvent};

    #[test]
    fn markdown_excludes_commentary_and_tools() {
        let transcript = Transcript {
            session: SessionSummary {
                id: "12345678-rest".to_owned(),
                path: PathBuf::from("session.jsonl"),
                workspace: "/tmp/demo".to_owned(),
                created_at_ms: 0,
                source: "cli".to_owned(),
                cli_version: None,
                agent_path: None,
                archived: false,
                size_bytes: 0,
                prompts: vec![],
            },
            events: vec![
                TranscriptEvent {
                    sequence: 0,
                    timestamp: None,
                    turn_id: Some("turn-1".to_owned()),
                    kind: EventKind::User,
                    title: None,
                    text: "injected\n\nactual".to_owned(),
                    clean_text: Some("actual".to_owned()),
                    include_in_clean: true,
                },
                TranscriptEvent {
                    sequence: 1,
                    timestamp: None,
                    turn_id: Some("turn-1".to_owned()),
                    kind: EventKind::ToolCall,
                    title: Some("shell".to_owned()),
                    text: "secret procedure".to_owned(),
                    clean_text: None,
                    include_in_clean: false,
                },
                TranscriptEvent {
                    sequence: 2,
                    timestamp: None,
                    turn_id: Some("turn-1".to_owned()),
                    kind: EventKind::Answer,
                    title: None,
                    text: "done".to_owned(),
                    clean_text: None,
                    include_in_clean: true,
                },
            ],
            malformed_lines: 0,
        };
        let markdown = render_markdown(&transcript);
        assert!(markdown.contains("### User\n\nactual"));
        assert!(markdown.contains("### Assistant\n\ndone"));
        assert!(!markdown.contains("secret procedure"));
        assert!(!markdown.contains("injected"));
    }
}
