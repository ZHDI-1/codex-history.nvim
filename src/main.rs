use std::{
    io::{self, IsTerminal, stdout},
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use codex_history::{
    app::{App, AppAction},
    export, machine,
    model::ViewMode,
    store::{self, CodexSource},
    ui,
};
use crossterm::{
    cursor,
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};

#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// Codex data directory (defaults to $CODEX_HOME or ~/.codex)
    #[arg(long, value_name = "PATH", global = true)]
    codex_home: Option<PathBuf>,

    /// Directory where Markdown exports are created
    #[arg(long, value_name = "PATH", default_value = ".", global = true)]
    export_dir: PathBuf,

    /// Hide sessions from the archived_sessions directory
    #[arg(long, global = true)]
    active_only: bool,

    /// Open transcripts in full mode instead of reconstructed human turns
    #[arg(long)]
    full: bool,

    #[command(subcommand)]
    command: Option<CliCommand>,
}

#[derive(Debug, Subcommand)]
enum CliCommand {
    /// Print the workspace/session catalog as JSON
    Catalog,
    /// Print one parsed transcript as JSON
    Transcript {
        /// Session ID from the catalog command
        session_id: String,
        /// Transcript visibility mode
        #[arg(long, value_enum, default_value_t = TranscriptMode::Answers)]
        mode: TranscriptMode,
    },
    /// Export reconstructed human turns, then print the result as JSON
    Export {
        /// Session ID from the catalog command
        session_id: String,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum TranscriptMode {
    Full,
    Answers,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let source = CodexSource::discover(cli.codex_home, !cli.active_only)?;
    if let Some(command) = cli.command {
        return run_machine_command(command, &source, &cli.export_dir);
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        anyhow::bail!("codex-history requires an interactive terminal")
    }

    let scan = store::scan(&source)?;
    let mode = if cli.full {
        ViewMode::Full
    } else {
        ViewMode::AnswersOnly
    };
    let mut app = App::new(scan.workspaces, cli.export_dir, mode);
    if !scan.warnings.is_empty() {
        app.set_status(format!(
            "Loaded with {} skipped file{}; press r to retry",
            scan.warnings.len(),
            if scan.warnings.len() == 1 { "" } else { "s" }
        ));
    }

    install_panic_terminal_restore();
    let mut guard = TerminalGuard::enter()?;
    let result = run(&mut guard.terminal, &mut app, &source);
    drop(guard);
    result
}

fn run_machine_command(
    command: CliCommand,
    source: &CodexSource,
    export_dir: &std::path::Path,
) -> Result<()> {
    let value = match command {
        CliCommand::Catalog => machine::catalog(source)?,
        CliCommand::Transcript { session_id, mode } => machine::transcript(
            source,
            &session_id,
            match mode {
                TranscriptMode::Full => ViewMode::Full,
                TranscriptMode::Answers => ViewMode::AnswersOnly,
            },
        )?,
        CliCommand::Export { session_id } => {
            let session = machine::resolve_session(source, &session_id)?;
            let transcript = store::load_transcript(&session)?;
            let path = export::export_answers(&transcript, export_dir)?;
            serde_json::json!({
                "protocol_version": machine::PROTOCOL_VERSION,
                "path": path,
                "session_id": session_id,
            })
        }
    };
    println!("{}", serde_json::to_string(&value)?);
    Ok(())
}

fn run(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
    source: &CodexSource,
) -> Result<()> {
    loop {
        terminal.draw(|frame| ui::draw(frame, app))?;
        if !event::poll(Duration::from_millis(250))? {
            continue;
        }
        let action = match event::read()? {
            Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                app.handle_key(key)
            }
            Event::Paste(text) => {
                app.insert_paste(&text);
                AppAction::None
            }
            Event::Mouse(mouse) => {
                use crossterm::event::MouseEventKind;
                match mouse.kind {
                    MouseEventKind::ScrollUp => app.handle_key(crossterm::event::KeyEvent::new(
                        crossterm::event::KeyCode::Up,
                        crossterm::event::KeyModifiers::NONE,
                    )),
                    MouseEventKind::ScrollDown => app.handle_key(crossterm::event::KeyEvent::new(
                        crossterm::event::KeyCode::Down,
                        crossterm::event::KeyModifiers::NONE,
                    )),
                    _ => AppAction::None,
                }
            }
            _ => AppAction::None,
        };

        match action {
            AppAction::None => {}
            AppAction::Quit => return Ok(()),
            AppAction::LoadSession(session) => match store::load_transcript(&session) {
                Ok(transcript) => app.open_transcript(transcript),
                Err(error) => app.set_status(format!("Could not load session: {error:#}")),
            },
            AppAction::ReloadTranscript(session) => match store::scan(source) {
                Ok(scan) => {
                    let refreshed = scan
                        .workspaces
                        .iter()
                        .flat_map(|workspace| &workspace.sessions)
                        .find(|candidate| candidate.path == session.path)
                        .cloned()
                        .unwrap_or(session);
                    app.replace_catalog(scan.workspaces);
                    match store::load_transcript(&refreshed) {
                        Ok(transcript) => app.open_transcript(transcript),
                        Err(error) => {
                            app.set_status(format!("Could not reload session: {error:#}"))
                        }
                    }
                }
                Err(error) => app.set_status(format!("Refresh failed: {error:#}")),
            },
            AppAction::ReloadCatalog => match store::scan(source) {
                Ok(scan) => {
                    let count = scan
                        .workspaces
                        .iter()
                        .map(|ws| ws.sessions.len())
                        .sum::<usize>();
                    app.replace_catalog(scan.workspaces);
                    if scan.warnings.is_empty() {
                        app.set_status(format!("Refreshed {count} sessions"));
                    } else {
                        app.set_status(format!(
                            "Refreshed {count} sessions; skipped {} files",
                            scan.warnings.len()
                        ));
                    }
                }
                Err(error) => app.set_status(format!("Refresh failed: {error:#}")),
            },
            AppAction::Export => {
                if let Some(transcript) = &app.transcript {
                    match export::export_answers(transcript, &app.export_dir) {
                        Ok(path) => app.set_status(format!("Exported {}", path.display())),
                        Err(error) => app.set_status(format!("Export failed: {error:#}")),
                    }
                }
            }
        }
    }
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<std::io::Stdout>>,
}

impl TerminalGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode().context("enable terminal raw mode")?;
        if let Err(error) = execute!(
            stdout(),
            EnterAlternateScreen,
            EnableMouseCapture,
            cursor::Hide
        ) {
            let _ = disable_raw_mode();
            return Err(error).context("enter alternate terminal screen");
        }
        let terminal = match Terminal::new(CrosstermBackend::new(stdout())) {
            Ok(terminal) => terminal,
            Err(error) => {
                restore_terminal();
                return Err(error).context("initialize terminal");
            }
        };
        Ok(Self { terminal })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

fn restore_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(
        stdout(),
        LeaveAlternateScreen,
        DisableMouseCapture,
        cursor::Show
    );
}

fn install_panic_terminal_restore() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}
