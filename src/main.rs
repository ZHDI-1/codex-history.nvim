use std::{
    io::{self, IsTerminal, Write, stdout},
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use codex_history::{
    app::{App, AppAction, FuzzyRequest},
    backend::{
        BackendOptions, HistoryBackend, builtin_backends, create_backend, default_machine_backend,
    },
    export, machine,
    model::ViewMode,
    store,
    theme::{self, Palette, ThemeChoice},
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
    /// History provider. Interactive mode shows a picker when omitted.
    #[arg(long, value_parser = backend_value_parser(), global = true)]
    backend: Option<String>,

    /// Codex data directory (defaults to $CODEX_HOME or ~/.codex)
    #[arg(long, value_name = "PATH", global = true)]
    codex_home: Option<PathBuf>,

    /// Pi agent directory (defaults to $PI_CODING_AGENT_DIR or ~/.pi/agent)
    #[arg(long, value_name = "PATH", global = true)]
    pi_home: Option<PathBuf>,

    /// Pi sessions root (overrides $PI_CODING_AGENT_SESSION_DIR and --pi-home/sessions)
    #[arg(long, value_name = "PATH", global = true)]
    pi_sessions_dir: Option<PathBuf>,

    /// Claude Code config directory (defaults to $CLAUDE_CONFIG_DIR or ~/.claude)
    #[arg(long, value_name = "PATH", global = true)]
    claude_home: Option<PathBuf>,

    /// Directory where Markdown exports are created
    #[arg(long, value_name = "PATH", default_value = ".", global = true)]
    export_dir: PathBuf,

    /// Hide Codex sessions from archived_sessions (Codex only)
    #[arg(long, global = true)]
    active_only: bool,

    /// Open transcripts in full mode instead of the clean chronological view
    #[arg(long, global = true)]
    full: bool,

    /// Gruvbox variant (auto detects the terminal once at startup)
    #[arg(long, value_enum, default_value_t = ThemeChoice::Auto, global = true)]
    theme: ThemeChoice,

    /// JSON file with semantic Gruvbox color overrides
    #[arg(long, value_name = "PATH", global = true)]
    theme_file: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<CliCommand>,
}

#[derive(Debug, Subcommand)]
enum CliCommand {
    /// Print the available history backends as JSON
    Backends,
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
    /// Print fuzzy-search candidates across every session as JSON
    Search {
        /// Transcript visibility mode used to build candidates
        #[arg(long, value_enum, default_value_t = TranscriptMode::Answers)]
        mode: TranscriptMode,
    },
    /// Export the clean chronological view, then print the result as JSON
    Export {
        /// Session ID from the catalog command
        session_id: String,
    },
}

fn backend_value_parser() -> clap::builder::PossibleValuesParser {
    clap::builder::PossibleValuesParser::new(
        builtin_backends()
            .into_iter()
            .map(|descriptor| descriptor.id),
    )
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum TranscriptMode {
    Full,
    Answers,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let options = BackendOptions {
        codex_home: cli.codex_home.clone(),
        pi_home: cli.pi_home.clone(),
        pi_sessions_dir: cli.pi_sessions_dir.clone(),
        claude_home: cli.claude_home.clone(),
        include_archived: !cli.active_only,
    };
    if let Some(command) = cli.command {
        return run_machine_command(command, cli.backend, &options, &cli.export_dir);
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        anyhow::bail!("codex-history requires an interactive terminal")
    }

    // Resolve once before crossterm starts its event reader/raw-screen lifecycle.
    // Machine commands returned above and never query a terminal or read theme files.
    let palette = theme::resolve(cli.theme, cli.theme_file.as_deref())?;
    let mode = if cli.full {
        ViewMode::Full
    } else {
        ViewMode::AnswersOnly
    };
    let (mut app, mut backend) = if let Some(id) = cli.backend.as_deref() {
        let backend = create_backend(id, &options)?;
        let descriptor = backend.metadata().descriptor;
        let scan = backend.scan()?;
        let mut app = App::new_selected(descriptor, scan.workspaces, cli.export_dir, mode, false);
        set_scan_warning(&mut app, &scan.warnings);
        (app, Some(backend))
    } else {
        let descriptors = builtin_backends();
        (App::new_picker(&descriptors, cli.export_dir, mode), None)
    };

    install_panic_terminal_restore();
    let mut guard = TerminalGuard::enter()?;
    let result = run(&mut guard, &mut app, &mut backend, &options, &palette);
    drop(guard);
    result
}

fn run_machine_command(
    command: CliCommand,
    selected: Option<String>,
    options: &BackendOptions,
    export_dir: &std::path::Path,
) -> Result<()> {
    if matches!(&command, CliCommand::Backends) {
        let value = machine::backends(&builtin_backends());
        println!("{}", serde_json::to_string(&value)?);
        return Ok(());
    }

    // Existing automation remains Codex-compatible when --backend is omitted.
    let backend = match selected {
        Some(id) => create_backend(&id, options)?,
        None => default_machine_backend(options)?,
    };
    let value = match command {
        CliCommand::Backends => unreachable!(),
        CliCommand::Catalog => machine::catalog(backend.as_ref())?,
        CliCommand::Transcript { session_id, mode } => {
            machine::transcript(backend.as_ref(), &session_id, transcript_mode(mode))?
        }
        CliCommand::Search { mode } => machine::search(backend.as_ref(), transcript_mode(mode))?,
        CliCommand::Export { session_id } => {
            let session = machine::resolve_session(backend.as_ref(), &session_id)?;
            let transcript = backend.load_transcript(&session)?;
            let path = export::export_answers(&transcript, export_dir)?;
            serde_json::json!({
                "protocol_version": machine::PROTOCOL_VERSION,
                "backend": session.backend,
                "backend_label": session.backend_label,
                "path": path,
                "session_id": session_id,
            })
        }
    };
    println!("{}", serde_json::to_string(&value)?);
    Ok(())
}

fn transcript_mode(mode: TranscriptMode) -> ViewMode {
    match mode {
        TranscriptMode::Full => ViewMode::Full,
        TranscriptMode::Answers => ViewMode::AnswersOnly,
    }
}

fn set_scan_warning(app: &mut App, warnings: &[String]) {
    if !warnings.is_empty() {
        app.set_status(format!(
            "Loaded with {} skipped file{}; press r to retry",
            warnings.len(),
            if warnings.len() == 1 { "" } else { "s" }
        ));
    }
}

fn run(
    terminal: &mut TerminalGuard,
    app: &mut App,
    backend: &mut Option<Box<dyn HistoryBackend>>,
    options: &BackendOptions,
    palette: &Palette,
) -> Result<()> {
    loop {
        terminal
            .terminal
            .draw(|frame| ui::draw(frame, app, palette))?;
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
            AppAction::SelectBackend(id) => select_backend(app, backend, options, &id),
            AppAction::DeselectBackend => *backend = None,
            AppAction::FuzzySearch => {
                let request = app.fuzzy_request();
                if request.candidates.is_empty() {
                    app.set_status("No candidates in the current scope");
                    continue;
                }
                match terminal.fuzzy_select(&request) {
                    Ok(Some(index)) => {
                        if let Some(candidate) = request.candidates.get(index) {
                            let action = app.apply_fuzzy_selection(candidate.target.clone());
                            apply_navigation_action(app, backend, options, action);
                        }
                    }
                    Ok(None) => {}
                    Err(error) => app.set_error(format!("Fuzzy search failed: {error:#}")),
                }
            }
            AppAction::GlobalFuzzySearch => {
                let Some(active_backend) = backend.as_deref() else {
                    app.set_status("Select a backend before searching sessions");
                    continue;
                };
                app.set_status("Building global search candidates…");
                terminal
                    .terminal
                    .draw(|frame| ui::draw(frame, app, palette))?;
                let (candidates, warnings) =
                    store::global_search_candidates(active_backend, &app.workspaces, app.view_mode);
                let request = app.global_fuzzy_request(&candidates);
                if request.candidates.is_empty() {
                    app.set_status("No transcript events in the global search scope");
                    continue;
                }
                match terminal.fuzzy_select(&request) {
                    Ok(Some(index)) => {
                        if let Some(candidate) = request.candidates.get(index) {
                            let action = app.apply_fuzzy_selection(candidate.target.clone());
                            apply_navigation_action(app, backend, options, action);
                        }
                    }
                    Ok(None) if !warnings.is_empty() => app.set_status(format!(
                        "Global search skipped {} unreadable session(s)",
                        warnings.len()
                    )),
                    Ok(None) => app.status = None,
                    Err(error) => app.set_error(format!("Global search failed: {error:#}")),
                }
            }
            AppAction::LoadSession(_)
            | AppAction::LoadSessionAt(_, _)
            | AppAction::LoadSessionLine(_, _, _) => {
                apply_navigation_action(app, backend, options, action)
            }
            AppAction::ReloadTranscript(session) => {
                let Some(active_backend) = backend.as_deref() else {
                    app.set_status("No backend selected");
                    continue;
                };
                match active_backend.scan() {
                    Ok(scan) => {
                        let refreshed = scan
                            .workspaces
                            .iter()
                            .flat_map(|workspace| &workspace.sessions)
                            .find(|candidate| candidate.path == session.path)
                            .cloned()
                            .unwrap_or(session);
                        app.replace_catalog(scan.workspaces);
                        match active_backend.load_transcript(&refreshed) {
                            Ok(transcript) => app.open_transcript(transcript),
                            Err(error) => {
                                app.set_error(format!("Could not reload session: {error:#}"))
                            }
                        }
                    }
                    Err(error) => app.set_error(format!("Refresh failed: {error:#}")),
                }
            }
            AppAction::ReloadCatalog => {
                let Some(active_backend) = backend.as_deref() else {
                    app.set_status("No backend selected");
                    continue;
                };
                match active_backend.scan() {
                    Ok(scan) => {
                        let count = scan
                            .workspaces
                            .iter()
                            .map(|workspace| workspace.sessions.len())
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
                    Err(error) => app.set_error(format!("Refresh failed: {error:#}")),
                }
            }
            AppAction::Export => {
                let result = app
                    .transcript
                    .as_ref()
                    .map(|transcript| export::export_answers(transcript, &app.export_dir));
                if let Some(result) = result {
                    match result {
                        Ok(path) => app.set_status(format!("Exported {}", path.display())),
                        Err(error) => app.set_error(format!("Export failed: {error:#}")),
                    }
                }
            }
        }
    }
}

fn select_backend(
    app: &mut App,
    backend: &mut Option<Box<dyn HistoryBackend>>,
    options: &BackendOptions,
    id: &str,
) {
    let candidate = match create_backend(id, options) {
        Ok(candidate) => candidate,
        Err(error) => {
            app.set_error(format!("Could not initialize backend: {error:#}"));
            return;
        }
    };
    let scan = match candidate.scan() {
        Ok(scan) => scan,
        Err(error) => {
            app.set_error(format!("Could not scan backend: {error:#}"));
            return;
        }
    };
    let descriptor = candidate.metadata().descriptor;
    app.select_backend(descriptor, scan.workspaces);
    set_scan_warning(app, &scan.warnings);
    *backend = Some(candidate);
}

fn apply_navigation_action(
    app: &mut App,
    backend: &mut Option<Box<dyn HistoryBackend>>,
    options: &BackendOptions,
    action: AppAction,
) {
    match action {
        AppAction::SelectBackend(id) => select_backend(app, backend, options, &id),
        AppAction::LoadSession(session) => {
            let Some(active_backend) = backend.as_deref() else {
                app.set_status("No backend selected");
                return;
            };
            match active_backend.load_transcript(&session) {
                Ok(transcript) => app.open_transcript(transcript),
                Err(error) => app.set_error(format!("Could not load session: {error:#}")),
            }
        }
        AppAction::LoadSessionLine(session, event_index, line_index) => {
            let Some(active_backend) = backend.as_deref() else {
                app.set_status("No backend selected");
                return;
            };
            match active_backend.load_transcript(&session) {
                Ok(transcript) => app.open_transcript_line(transcript, event_index, line_index),
                Err(error) => app.set_error(format!("Could not load session: {error:#}")),
            }
        }
        AppAction::LoadSessionAt(session, event_index) => {
            let Some(active_backend) = backend.as_deref() else {
                app.set_status("No backend selected");
                return;
            };
            match active_backend.load_transcript(&session) {
                Ok(transcript) => app.open_transcript_at(transcript, Some(event_index)),
                Err(error) => app.set_error(format!("Could not load session: {error:#}")),
            }
        }
        _ => {}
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

    fn fuzzy_select(&mut self, request: &FuzzyRequest) -> Result<Option<usize>> {
        restore_terminal();
        let selection = run_fzf(request);
        let resumed = self.resume();
        resumed?;
        selection
    }

    fn resume(&mut self) -> Result<()> {
        enable_raw_mode().context("re-enable terminal raw mode")?;
        if let Err(error) = execute!(
            stdout(),
            EnterAlternateScreen,
            EnableMouseCapture,
            cursor::Hide
        ) {
            let _ = disable_raw_mode();
            return Err(error).context("resume alternate terminal screen");
        }
        let area = self
            .terminal
            .size()
            .context("read terminal size after fzf")?
            .into();
        self.terminal
            .resize(area)
            .context("redraw terminal after fzf")?;
        Ok(())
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

const PREVIEW_COMMAND: &str = r#"awk -v focus={5} 'NR == focus {printf "\033[1;7m› %s\033[0m\n", $0; next} {print "  " $0}' {4}"#;

fn fzf_command(request: &FuzzyRequest) -> Command {
    let has_preview = request
        .candidates
        .iter()
        .any(|candidate| candidate.preview.is_some());
    let mut command = Command::new("fzf");
    if has_preview {
        // fzf shell-quotes the file/row placeholders; chat is read as data by awk.
        command.args([
            "--no-hscroll",
            "--preview", PREVIEW_COMMAND,
            "--preview-window=right,55%,wrap,~3,+{5}/3,<100(down,60%,~3,+{5}/3)",
            "--bind=ctrl-/:toggle-preview,ctrl-u:preview-half-page-up,ctrl-d:preview-half-page-down",
        ]);
    }
    command
        .args([
            "--no-multi",
            "--layout=reverse",
            "--border=rounded",
            "--delimiter=\t",
            "--with-nth=2",
            // Matching uses the single displayed field after --with-nth.
            "--nth=1",
        ])
        .args(["--prompt", &format!("{}> ", request.prompt)])
        .args([
            "--header",
            &if has_preview {
                format!("{} lines · ↑↓ select · Enter open line · Ctrl-/ preview · Ctrl-U/D scroll · Esc cancel", request.candidates.len())
            } else {
                format!("{} candidates · Enter open · Esc cancel", request.candidates.len())
            },
        ])
        .args(["--query", &request.query])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    command
}

fn preview_files(
    request: &FuzzyRequest,
) -> Result<std::collections::HashMap<usize, tempfile::NamedTempFile>> {
    let mut files = std::collections::HashMap::new();
    for candidate in &request.candidates {
        if let Some(preview) = &candidate.preview {
            let key = std::sync::Arc::as_ptr(preview) as usize;
            if let std::collections::hash_map::Entry::Vacant(entry) = files.entry(key) {
                let mut file =
                    tempfile::NamedTempFile::new().context("create private transcript preview")?;
                for line in &preview.lines {
                    writeln!(file, "{}", codex_history::search::plain_line(line))?;
                }
                file.flush()?;
                entry.insert(file);
            }
        }
    }
    Ok(files)
}

fn run_fzf(request: &FuzzyRequest) -> Result<Option<usize>> {
    // One private file per session, kept alive only for this picker. Never put
    // a full transcript in every line's fzf input or a shell argument.
    let previews = preview_files(request)?;
    let mut child = fzf_command(request)
        .spawn()
        .context("start fzf (is the fzf executable installed?)")?;

    if let Some(mut stdin) = child.stdin.take() {
        for (index, candidate) in request.candidates.iter().enumerate() {
            let display = codex_history::search::plain_line(&candidate.display);
            let search_text = codex_history::search::plain_line(&candidate.search_text);
            let preview = candidate
                .preview
                .as_ref()
                .map(|preview| {
                    previews[&(std::sync::Arc::as_ptr(preview) as usize)]
                        .path()
                        .to_string_lossy()
                        .into_owned()
                })
                .unwrap_or_default();
            let focus = candidate.preview_line;
            if let Err(error) = writeln!(
                stdin,
                "{index}\t{display}\t{search_text}\t{preview}\t{focus}"
            ) {
                if error.kind() != io::ErrorKind::BrokenPipe {
                    return Err(error).context("send candidates to fzf");
                }
                break;
            }
        }
    }

    let output = child.wait_with_output().context("wait for fzf")?;
    if !output.status.success() {
        return match output.status.code() {
            Some(1 | 130) | None => Ok(None),
            Some(code) => anyhow::bail!("fzf exited with status {code}"),
        };
    }
    let selected = String::from_utf8_lossy(&output.stdout);
    Ok(selected
        .split_once('\t')
        .and_then(|(index, _)| index.trim().parse::<usize>().ok()))
}

#[cfg(test)]
mod search_tests {
    use super::*;
    use codex_history::app::{FuzzyCandidate, FuzzyTarget};

    #[test]
    fn fzf_matches_display_not_preview_and_keeps_original_identity() {
        if Command::new("fzf").arg("--version").output().is_err() {
            return; // fzf is optional on build-only machines.
        }
        let request = FuzzyRequest {
            prompt: "Lines".into(),
            query: String::new(),
            candidates: vec![FuzzyCandidate {
                target: FuzzyTarget::TranscriptLine {
                    event_index: 2,
                    line_index: 30,
                },
                display: "visible needle · L31".into(),
                search_text: "hidden index".into(),
                preview: Some(std::sync::Arc::new(
                    codex_history::search::TranscriptPreview {
                        lines: vec!["context-only".into(), "visible needle".into()],
                        event_body_starts: vec![1],
                    },
                )),
                preview_line: 2,
            }],
        };
        for (query, matches) in [
            ("needle", true),
            ("context-only", false),
            ("hidden index", false),
        ] {
            let mut child = fzf_command(&request)
                .env_remove("FZF_DEFAULT_OPTS")
                .env_remove("FZF_DEFAULT_OPTS_FILE")
                .arg(format!("--filter={query}"))
                .spawn()
                .unwrap();
            let candidate = &request.candidates[0];
            writeln!(
                child.stdin.take().unwrap(),
                "0\t{}\t{}\t{}\t2",
                candidate.display,
                candidate.search_text,
                "/unused-preview-path"
            )
            .unwrap();
            let output = child.wait_with_output().unwrap();
            assert_eq!(output.status.success(), matches, "query: {query}");
            if matches {
                assert!(output.stdout.starts_with(b"0\t"));
            }
        }
    }

    #[test]
    fn full_previews_are_shared_private_files_cleaned_up_with_the_picker() {
        let preview = std::sync::Arc::new(codex_history::search::TranscriptPreview {
            lines: vec![
                "first line".into(),
                "\\033[2J $(not-a-command)\t中文\x1b[0m".into(),
                "last line".into(),
            ],
            event_body_starts: vec![1],
        });
        let candidate = FuzzyCandidate {
            target: FuzzyTarget::TranscriptEvent(0),
            display: "result".into(),
            search_text: "result".into(),
            preview: Some(preview),
            preview_line: 2,
        };
        let request = FuzzyRequest {
            prompt: "Lines".into(),
            query: String::new(),
            candidates: vec![candidate.clone(), candidate],
        };
        let files = preview_files(&request).unwrap();
        assert_eq!(files.len(), 1);
        let path = files.values().next().unwrap().path().to_owned();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "first line\n\\033[2J $(not-a-command) 中文 [0m\nlast line\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let command = PREVIEW_COMMAND
                .replace("{4}", "\"$1\"")
                .replace("{5}", "\"$2\"");
            let output = Command::new("sh")
                .args(["-c", &command, "preview"])
                .arg(&path)
                .arg("2")
                .output()
                .unwrap();
            assert!(output.status.success());
            let output = String::from_utf8(output.stdout).unwrap();
            assert!(output.starts_with("  first line\n"));
            assert!(output.contains("\x1b[1;7m› \\033[2J $(not-a-command) 中文 [0m\x1b[0m"));
            assert!(output.ends_with("  last line\n"));
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
                0
            );
        }
        drop(files);
        assert!(!path.exists());
    }
}

fn install_panic_terminal_restore() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}
