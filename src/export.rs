use std::{
    fs::{self, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

use crate::model::{ReplyKind, Transcript};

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
    output.push_str("# ");
    output.push_str(&session.backend_label);
    output.push_str(" session: ");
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
    output.push_str("- **View:** Chronological user prompts with the latest reply and status\n\n");

    for (turn_index, turn) in transcript.turns.iter().enumerate() {
        output.push_str(&format!(
            "---\n\n## Turn {}\n\n- **Outcome:** `{}`\n\n",
            turn_index + 1,
            turn.outcome.label()
        ));
        for (prompt_index, prompt) in turn.prompts.iter().enumerate() {
            output.push_str(if prompt_index == 0 {
                "### User\n\n"
            } else {
                "### User · Steering or queued prompt\n\n"
            });
            output.push_str(prompt.text.trim());
            output.push_str("\n\n");
        }
        if !turn.final_answers.is_empty() {
            output.push_str("### Assistant\n\n");
            for answer in &turn.final_answers {
                output.push_str(answer.text.trim());
                output.push_str("\n\n");
            }
        } else if let Some(partial) = &turn.partial_output {
            output.push_str(match turn.reply_kind {
                ReplyKind::Previous => "### Assistant · Earlier reply\n\n",
                _ => "### Assistant · Partial output\n\n",
            });
            output.push_str(partial.text.trim());
            output.push_str("\n\n");
        }
        if let Some(status) = &turn.status {
            output.push_str("### Status\n\n");
            output.push_str(status.trim());
            output.push_str("\n\n");
        }
    }

    if transcript.turns.is_empty() {
        output.push_str("_No human conversation turns were found in this session._\n");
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
    format!(
        "{}-{slug}-{date}-{}",
        transcript.session.backend,
        transcript.session.short_id()
    )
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
    use crate::model::{
        ConversationTurn, EventKind, ReplyKind, SessionSummary, TranscriptDiagnostics,
        TranscriptEvent, TurnOutcome,
    };

    #[test]
    fn markdown_excludes_commentary_and_tools() {
        let transcript = Transcript {
            session: SessionSummary {
                id: "12345678-rest".to_owned(),
                path: PathBuf::from("session.jsonl"),
                workspace: "/tmp/demo".to_owned(),
                created_at_ms: 0,
                backend: "codex".to_owned(),
                backend_label: "Codex".to_owned(),
                name: None,
                source: "cli".to_owned(),
                cli_version: None,
                schema_version: None,
                agent_path: None,
                archived: false,
                size_bytes: 0,
                prompts: vec![],
            },
            events: vec![TranscriptEvent {
                sequence: 1,
                timestamp: None,
                turn_id: Some("turn-1".to_owned()),
                kind: EventKind::ToolCall,
                title: Some("shell".to_owned()),
                text: "secret procedure".to_owned(),
                clean_text: None,
            }],
            clean_events: vec![],
            turns: vec![ConversationTurn {
                turn_id: Some("turn-1".to_owned()),
                sequence: 0,
                prompts: vec![TranscriptEvent {
                    sequence: 0,
                    timestamp: None,
                    turn_id: Some("turn-1".to_owned()),
                    kind: EventKind::User,
                    title: None,
                    text: "actual".to_owned(),
                    clean_text: None,
                }],
                final_answers: vec![TranscriptEvent {
                    sequence: 2,
                    timestamp: None,
                    turn_id: Some("turn-1".to_owned()),
                    kind: EventKind::Answer,
                    title: None,
                    text: "done".to_owned(),
                    clean_text: None,
                }],
                partial_output: None,
                outcome: TurnOutcome::Completed,
                status: None,
                reply_kind: ReplyKind::Completed,
                reply_id: None,
                hidden_replies: 0,
            }],
            diagnostics: TranscriptDiagnostics::default(),
            malformed_lines: 0,
        };
        let markdown = render_markdown(&transcript);
        assert!(markdown.contains("### User\n\nactual"));
        assert!(markdown.contains("### Assistant\n\ndone"));
        assert!(!markdown.contains("secret procedure"));
        assert!(!markdown.contains("injected"));
    }
}
