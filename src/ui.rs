use std::path::Path;

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Margin, Rect},
    style::{Modifier, Style, Stylize},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap},
};

use crate::{
    app::{App, AppStatus, InputPurpose, Screen},
    model::{EventKind, ViewMode, human_bytes, one_line},
    theme::Palette,
};

pub fn draw(frame: &mut Frame<'_>, app: &mut App, palette: &Palette) {
    let area = frame.area();
    frame.render_widget(
        Block::default().style(
            Style::default()
                .fg(palette.foreground)
                .bg(palette.background),
        ),
        area,
    );
    if area.width < 34 || area.height < 9 {
        frame.render_widget(
            Paragraph::new("Session History needs a terminal at least 34×9.")
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(3),
            Constraint::Length(2),
        ])
        .split(area);

    draw_header(frame, app, chunks[0], palette);
    match app.screen {
        Screen::Backends => draw_backends(frame, app, chunks[1], palette),
        Screen::Workspaces => draw_workspaces(frame, app, chunks[1], palette),
        Screen::Sessions => draw_sessions(frame, app, chunks[1], palette),
        Screen::Transcript => draw_transcript(frame, app, chunks[1], palette),
    }
    draw_footer(frame, app, chunks[2], palette);

    if app.help {
        draw_help(frame, area, palette);
    }
}

fn draw_header(frame: &mut Frame<'_>, app: &App, area: Rect, palette: &Palette) {
    let brand = app
        .backend
        .map(|backend| format!(" {} HISTORY ", backend.label.to_uppercase()))
        .unwrap_or_else(|| " SESSION HISTORY ".to_owned());
    let mut spans = vec![Span::styled(
        brand,
        Style::default()
            .fg(palette.accent_fg)
            .bg(palette.accent)
            .bold(),
    )];
    spans.push(Span::raw("  "));
    spans.push(Span::styled(
        if app.screen == Screen::Backends {
            "Backends"
        } else {
            "Workspaces"
        },
        Style::default().fg(palette.foreground),
    ));
    if let Some(workspace) = app.active_workspace_ref() {
        spans.push(Span::styled("  /  ", Style::default().fg(palette.muted)));
        spans.push(Span::styled(
            workspace.name(),
            Style::default().fg(palette.foreground),
        ));
    }
    if let Some(transcript) = &app.transcript {
        spans.push(Span::styled("  /  ", Style::default().fg(palette.muted)));
        spans.push(Span::styled(
            one_line(&transcript.session.title(), 45),
            Style::default().fg(palette.foreground),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans))
            .block(
                Block::default()
                    .borders(Borders::BOTTOM)
                    .border_style(Style::default().fg(palette.border)),
            )
            .alignment(Alignment::Left),
        area,
    );
}

fn draw_backends(frame: &mut Frame<'_>, app: &App, area: Rect, palette: &Palette) {
    let columns = detail_columns(area);
    let items = app
        .backends
        .iter()
        .map(|backend| {
            ListItem::new(vec![
                Line::styled(
                    backend.label,
                    Style::default().fg(palette.foreground).bold(),
                ),
                Line::styled(backend.description, Style::default().fg(palette.muted)),
            ])
        })
        .collect::<Vec<_>>();
    let list = List::new(items)
        .block(panel(
            format!(" Backends · {} ", app.backends.len()),
            palette,
        ))
        .highlight_style(
            Style::default()
                .bg(palette.selection_bg)
                .fg(palette.selection_fg),
        )
        .highlight_symbol("▸ ")
        .repeat_highlight_symbol(true);
    let mut state = ListState::default()
        .with_selected((!app.backends.is_empty()).then_some(app.backend_cursor));
    frame.render_stateful_widget(list, columns[0], &mut state);

    if columns.len() > 1 {
        let detail = app.backends.get(app.backend_cursor).map_or_else(
            || Text::from("No backend selected"),
            |backend| {
                Text::from(vec![
                    Line::styled(backend.label, Style::default().fg(palette.accent).bold()),
                    Line::raw(""),
                    Line::raw(backend.description),
                    Line::raw(""),
                    Line::styled("ENTER", Style::default().fg(palette.accent).bold()),
                    Line::raw("Scan this backend's local sessions"),
                ])
            },
        );
        frame.render_widget(
            Paragraph::new(detail)
                .block(panel(" Details ", palette))
                .wrap(Wrap { trim: false }),
            columns[1],
        );
    }
}

fn draw_workspaces(frame: &mut Frame<'_>, app: &App, area: Rect, palette: &Palette) {
    let columns = detail_columns(area);
    let indices = app.filtered_workspace_indices();
    let items = indices
        .iter()
        .map(|index| {
            let workspace = &app.workspaces[*index];
            ListItem::new(vec![
                Line::from(vec![
                    Span::styled(
                        workspace.name(),
                        Style::default().fg(palette.foreground).bold(),
                    ),
                    Span::styled(
                        format!("  {} sessions", workspace.sessions.len()),
                        Style::default().fg(palette.accent),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(
                        short_path(&workspace.path),
                        Style::default().fg(palette.muted),
                    ),
                    Span::styled(
                        format!("  ·  {}", workspace.updated_label()),
                        Style::default().fg(palette.muted),
                    ),
                ]),
            ])
        })
        .collect::<Vec<_>>();

    let title = if app.workspace_filter.is_empty() {
        format!(" Workspaces · {} ", indices.len())
    } else {
        format!(" Workspaces · {} matched ", indices.len())
    };
    let list = List::new(items)
        .block(panel(title, palette))
        .highlight_style(
            Style::default()
                .bg(palette.selection_bg)
                .fg(palette.selection_fg),
        )
        .highlight_symbol("▸ ")
        .repeat_highlight_symbol(true);
    let mut state =
        ListState::default().with_selected((!indices.is_empty()).then_some(app.workspace_cursor));
    frame.render_stateful_widget(list, columns[0], &mut state);

    if columns.len() > 1 {
        let detail = app.selected_workspace().map_or_else(
            || Text::from("No workspace selected"),
            |workspace| {
                Text::from(vec![
                    Line::styled(workspace.name(), Style::default().fg(palette.accent).bold()),
                    Line::raw(""),
                    Line::styled("PATH", Style::default().fg(palette.muted).bold()),
                    Line::raw(workspace.path.clone()),
                    Line::raw(""),
                    Line::styled("ACTIVITY", Style::default().fg(palette.muted).bold()),
                    Line::raw(format!("{} sessions", workspace.sessions.len())),
                    Line::raw(format!("{} user prompts", workspace.prompt_count())),
                    Line::raw(format!("Latest: {}", workspace.updated_label())),
                    Line::raw(""),
                    Line::styled("ENTER", Style::default().fg(palette.accent).bold()),
                    Line::raw("Browse sessions in this workspace"),
                ])
            },
        );
        frame.render_widget(
            Paragraph::new(detail)
                .block(panel(" Details ", palette))
                .wrap(Wrap { trim: false }),
            columns[1],
        );
    }
}

fn draw_sessions(frame: &mut Frame<'_>, app: &App, area: Rect, palette: &Palette) {
    let columns = detail_columns(area);
    let indices = app.filtered_session_indices();
    let workspace = app.active_workspace_ref();
    let items = workspace
        .map(|workspace| {
            indices
                .iter()
                .map(|index| {
                    let session = &workspace.sessions[*index];
                    let badge = if session.agent_path.is_some() {
                        "SUBAGENT"
                    } else if session.archived {
                        "ARCHIVED"
                    } else {
                        "ACTIVE"
                    };
                    ListItem::new(vec![
                        Line::from(vec![Span::styled(
                            one_line(&session.title(), 76),
                            Style::default().fg(palette.foreground).bold(),
                        )]),
                        Line::from(vec![
                            Span::styled(
                                session.timestamp_label(),
                                Style::default().fg(palette.muted),
                            ),
                            Span::styled(
                                format!("  {badge}"),
                                Style::default().fg(palette.accent).bold(),
                            ),
                            Span::styled(
                                format!(
                                    "  {} prompts  ·  {}",
                                    session.prompts.len(),
                                    human_bytes(session.size_bytes)
                                ),
                                Style::default().fg(palette.muted),
                            ),
                        ]),
                    ])
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let title = if app.session_filter.is_empty() {
        format!(" Sessions · {} ", indices.len())
    } else {
        format!(" Sessions · {} matched ", indices.len())
    };
    let list = List::new(items)
        .block(panel(title, palette))
        .highlight_style(
            Style::default()
                .bg(palette.selection_bg)
                .fg(palette.selection_fg),
        )
        .highlight_symbol("▸ ")
        .repeat_highlight_symbol(true);
    let mut state =
        ListState::default().with_selected((!indices.is_empty()).then_some(app.session_cursor));
    frame.render_stateful_widget(list, columns[0], &mut state);

    if columns.len() > 1 {
        let detail = app.selected_session().map_or_else(
            || Text::from("No session selected"),
            |session| {
                Text::from(vec![
                    Line::styled(session.title(), Style::default().fg(palette.accent).bold()),
                    Line::raw(""),
                    Line::styled("SESSION", Style::default().fg(palette.muted).bold()),
                    Line::raw(format!("ID: {}", session.id)),
                    Line::raw(format!("Started: {}", session.timestamp_label())),
                    Line::raw(format!("Source: {}", session.source)),
                    Line::raw(format!(
                        "Agent: {}",
                        session.agent_path.as_deref().unwrap_or("primary")
                    )),
                    Line::raw(match (&session.cli_version, session.schema_version) {
                        (Some(version), _) => {
                            format!("{} CLI: {version}", session.backend_label)
                        }
                        (_, Some(version)) => format!("Storage schema: v{version}"),
                        _ => "Version: unknown".to_owned(),
                    }),
                    Line::raw(format!("Size: {}", human_bytes(session.size_bytes))),
                    Line::raw(""),
                    Line::styled("ENTER", Style::default().fg(palette.accent).bold()),
                    Line::raw("Open the transcript"),
                ])
            },
        );
        frame.render_widget(
            Paragraph::new(detail)
                .block(panel(" Details ", palette))
                .wrap(Wrap { trim: false }),
            columns[1],
        );
    }
}

fn draw_transcript(frame: &mut Frame<'_>, app: &mut App, area: Rect, palette: &Palette) {
    let mode = match app.view_mode {
        ViewMode::Full => " FULL TRANSCRIPT ",
        ViewMode::AnswersOnly => " HUMAN TURNS + ANSWERS / STATUS ",
    };
    let counts = app.transcript.as_ref().map(|transcript| {
        let diagnostics = &transcript.diagnostics;
        let mut parts = vec![
            format!("{} human turns", transcript.turns.len()),
            format!("{} selected final answers", transcript.clean_answer_count()),
            human_bytes(transcript.session.size_bytes),
        ];
        for (count, label) in [
            (diagnostics.aborted_turns, "aborted"),
            (diagnostics.rolled_back_turns, "rolled back"),
            (diagnostics.compacted_windows, "compacted windows"),
            (
                diagnostics.duplicate_indexed_prompts,
                "duplicate index prompts ignored",
            ),
            (
                diagnostics.recovered_indexed_prompts,
                "prompts recovered from history.jsonl",
            ),
            (transcript.malformed_lines, "skipped records"),
        ] {
            if count > 0 {
                parts.push(format!("{count} {label}"));
            }
        }
        format!(" {} ", parts.join(" · "))
    });
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.border))
        .title(Span::styled(
            mode,
            Style::default()
                .fg(palette.accent_fg)
                .bg(palette.accent)
                .bold(),
        ))
        .title_bottom(
            Line::styled(
                counts.unwrap_or_default(),
                Style::default().fg(palette.muted),
            )
            .right_aligned(),
        )
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    app.viewport_height = inner.height as usize;
    app.ensure_rendered(inner.width as usize);

    if app.rendered.lines.is_empty() {
        frame.render_widget(
            Paragraph::new("No displayable transcript events were found.")
                .alignment(Alignment::Center)
                .fg(palette.muted),
            inner,
        );
        return;
    }

    let end = (app.scroll + app.viewport_height).min(app.rendered.lines.len());
    let lines = app.rendered.lines[app.scroll..end]
        .iter()
        .enumerate()
        .map(|(offset, line)| {
            let absolute = app.scroll + offset;
            let mut style = line_style(line.kind, line.header, palette);
            if app.search_match == Some(absolute) {
                style = style.bg(palette.search_bg).fg(palette.search_fg);
            }
            Line::styled(line.text.clone(), style)
        })
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_footer(frame: &mut Frame<'_>, app: &App, area: Rect, palette: &Palette) {
    let content = if let Some(input) = &app.input {
        let label = match input.purpose {
            InputPurpose::WorkspaceFilter | InputPurpose::SessionFilter => "Filter",
            InputPurpose::TranscriptSearch => "Search",
        };
        Line::from(vec![
            Span::styled(
                format!(" {label}: "),
                Style::default().fg(palette.accent).bold(),
            ),
            Span::styled(
                format!("{}█", input.value),
                Style::default().fg(palette.foreground),
            ),
            Span::styled(
                "  Enter apply · Esc cancel · Ctrl+U clear",
                Style::default().fg(palette.muted),
            ),
        ])
    } else if let Some(status) = &app.status {
        let (label, text, badge_fg, badge_bg, text_fg) = match status {
            AppStatus::Info(text) => (
                " INFO ",
                text,
                palette.accent_fg,
                palette.accent,
                palette.foreground,
            ),
            AppStatus::Error(text) => (
                " ERROR ",
                text,
                palette.background,
                palette.error,
                palette.error,
            ),
        };
        Line::from(vec![
            Span::styled(label, Style::default().fg(badge_fg).bg(badge_bg).bold()),
            Span::styled(format!(" {text}"), Style::default().fg(text_fg)),
        ])
    } else {
        let hints = match app.screen {
            Screen::Backends => {
                " ↑↓/jk move   Enter select backend   s fuzzy picker   ? help   q quit"
            }
            Screen::Workspaces | Screen::Sessions => {
                " ↑↓/jk move   Enter open   / filter   s/S scoped/global fzf   r refresh   ? help   q quit"
            }
            Screen::Transcript => {
                " ↑↓/jk scroll   v view   / search   s/S scoped/global fzf   n next   e export   ? help"
            }
        };
        Line::styled(hints, Style::default().fg(palette.muted))
    };
    frame.render_widget(
        Paragraph::new(content).block(
            Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(palette.border)),
        ),
        area,
    );
}

fn draw_help(frame: &mut Frame<'_>, area: Rect, palette: &Palette) {
    let popup = centered_rect(70, 72, area);
    frame.render_widget(Clear, popup);
    let text = Text::from(vec![
        Line::styled("Navigation", Style::default().fg(palette.accent).bold()),
        Line::raw("  ↑/↓ or j/k        Move or scroll"),
        Line::raw("  Enter or l         Open selection"),
        Line::raw("  Esc or h           Go back"),
        Line::raw("  PgUp/PgDn, g/G     Page, top, bottom"),
        Line::raw(""),
        Line::styled("Find and view", Style::default().fg(palette.accent).bold()),
        Line::raw("  /                  Filter lists or search transcript"),
        Line::raw("  s                  Fuzzy-pick lists / preview matching chat lines"),
        Line::raw("  S                  Search chat lines across every session"),
        Line::raw("  n / N              Next / previous transcript match"),
        Line::raw("  c                  Clear active filter/search"),
        Line::raw("  v or f             Toggle full / clean-turn view"),
        Line::raw(""),
        Line::styled(
            "Session actions",
            Style::default().fg(palette.accent).bold(),
        ),
        Line::raw("  e                  Export human turns and interrupted status"),
        Line::raw("  r                  Refresh catalog or reload transcript"),
        Line::raw("  q / Ctrl+C         Quit"),
        Line::raw(""),
        Line::styled("Press any key to close", Style::default().fg(palette.muted)),
    ]);
    frame.render_widget(
        Paragraph::new(text)
            .style(
                Style::default()
                    .fg(palette.foreground)
                    .bg(palette.background),
            )
            .block(
                Block::default()
                    .title(" Help ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(palette.accent))
                    .padding(Padding::uniform(1)),
            )
            .wrap(Wrap { trim: false }),
        popup,
    );
}

fn panel<'a>(title: impl Into<Line<'a>>, palette: &Palette) -> Block<'a> {
    Block::default()
        .style(
            Style::default()
                .fg(palette.foreground)
                .bg(palette.background),
        )
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.border))
        .padding(Padding::horizontal(1))
}

fn detail_columns(area: Rect) -> Vec<Rect> {
    if area.width >= 100 {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(68), Constraint::Percentage(32)])
            .split(area)
            .to_vec()
    } else {
        vec![area]
    }
}

fn line_style(kind: EventKind, header: bool, palette: &Palette) -> Style {
    if !header {
        return match kind {
            EventKind::Developer | EventKind::Custom | EventKind::System => {
                Style::default().fg(palette.system)
            }
            EventKind::Reasoning => Style::default().fg(palette.reasoning),
            EventKind::ToolCall => Style::default().fg(palette.tool_call),
            EventKind::ToolResult => Style::default().fg(palette.tool_result),
            _ => Style::default().fg(palette.foreground),
        };
    }
    let color = match kind {
        EventKind::User => palette.user,
        EventKind::Answer => palette.answer,
        EventKind::Commentary => palette.commentary,
        EventKind::Reasoning => palette.reasoning,
        EventKind::ToolCall => palette.tool_call,
        EventKind::ToolResult => palette.tool_result,
        EventKind::Developer | EventKind::Custom | EventKind::System => palette.system,
    };
    Style::default().fg(color).add_modifier(Modifier::BOLD)
}

fn short_path(path: &str) -> String {
    let Some(home) = dirs::home_dir() else {
        return path.to_owned();
    };
    let path_obj = Path::new(path);
    path_obj
        .strip_prefix(&home)
        .ok()
        .map(|rest| format!("~/{}", rest.display()))
        .unwrap_or_else(|| path.to_owned())
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
        .inner(Margin {
            horizontal: 0,
            vertical: 0,
        })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ratatui::{Terminal, backend::TestBackend, style::Color};

    use super::*;
    use crate::{
        backend::builtin_backends,
        model::{SessionSummary, Transcript, TranscriptDiagnostics, TranscriptEvent, ViewMode},
        theme::Palette,
    };

    fn picker_app() -> App {
        App::new_picker(&builtin_backends(), PathBuf::new(), ViewMode::AnswersOnly)
    }

    fn render(app: &mut App, palette: &Palette, width: u16, height: u16) -> TestBackend {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, app, palette)).unwrap();
        terminal.backend().clone()
    }

    fn find_text(backend: &TestBackend, needle: &str) -> (u16, u16) {
        let buffer = backend.buffer();
        for y in 0..buffer.area.height {
            let row = (0..buffer.area.width)
                .map(|x| buffer.cell((x, y)).unwrap().symbol())
                .collect::<String>();
            if let Some(x) = row.find(needle) {
                return (x as u16, y);
            }
        }
        panic!("render did not contain {needle:?}");
    }

    #[test]
    fn frame_selection_and_help_use_light_and_custom_backgrounds() {
        let mut palette = Palette::gruvbox_light();
        palette.background = Color::Rgb(1, 2, 3);
        palette.selection_bg = Color::Rgb(4, 5, 6);
        palette.selection_fg = Color::Rgb(7, 8, 9);
        let mut app = picker_app();
        let backend = render(&mut app, &palette, 120, 30);
        assert_eq!(
            backend.buffer().cell((119, 29)).unwrap().bg,
            palette.background
        );
        let selected = find_text(&backend, "Codex");
        let cell = backend.buffer().cell(selected).unwrap();
        assert_eq!(cell.bg, palette.selection_bg);
        assert_eq!(cell.fg, palette.selection_fg);

        app.help = true;
        let backend = render(&mut app, &palette, 120, 30);
        let navigation = find_text(&backend, "Navigation");
        assert_eq!(
            backend.buffer().cell(navigation).unwrap().bg,
            palette.background
        );

        let mut empty = App::new_picker(&[], PathBuf::new(), ViewMode::AnswersOnly);
        let backend = render(&mut empty, &palette, 120, 30);
        let empty_message = find_text(&backend, "No backend selected");
        assert_eq!(
            backend.buffer().cell(empty_message).unwrap().fg,
            palette.foreground
        );

        let backend = render(&mut empty, &palette, 20, 5);
        let tiny_message = find_text(&backend, "Session History");
        let cell = backend.buffer().cell(tiny_message).unwrap();
        assert_eq!(cell.fg, palette.foreground);
        assert_eq!(cell.bg, palette.background);
    }

    #[test]
    fn failure_status_uses_custom_error_color_and_info_resets_severity() {
        for mut palette in [Palette::gruvbox_dark(), Palette::gruvbox_light()] {
            palette.error = Color::Rgb(170, 20, 90);
            let mut app = picker_app();
            app.set_error("Could not load session");
            let backend = render(&mut app, &palette, 100, 24);
            let badge = find_text(&backend, "ERROR");
            assert_eq!(backend.buffer().cell(badge).unwrap().bg, palette.error);
            let message = find_text(&backend, "Could not load session");
            assert_eq!(backend.buffer().cell(message).unwrap().fg, palette.error);

            app.set_status("Refreshed sessions");
            let backend = render(&mut app, &palette, 100, 24);
            let badge = find_text(&backend, "INFO");
            assert_eq!(backend.buffer().cell(badge).unwrap().bg, palette.accent);
            let message = find_text(&backend, "Refreshed sessions");
            assert_eq!(
                backend.buffer().cell(message).unwrap().fg,
                palette.foreground
            );
        }
    }

    #[test]
    fn dark_transcript_search_and_semantic_header_use_palette_roles() {
        let mut app = picker_app();
        let session = SessionSummary {
            id: "session".into(),
            path: PathBuf::from("session.jsonl"),
            workspace: "/tmp/project".into(),
            created_at_ms: 0,
            backend: "codex".into(),
            backend_label: "Codex".into(),
            name: Some("Theme test".into()),
            source: "codex".into(),
            cli_version: None,
            schema_version: None,
            agent_path: None,
            archived: false,
            size_bytes: 10,
            prompts: Vec::new(),
        };
        let event = TranscriptEvent {
            sequence: 0,
            timestamp: None,
            turn_id: None,
            kind: EventKind::User,
            title: None,
            text: "search target".into(),
            clean_text: Some("search target".into()),
        };
        app.open_transcript(Transcript {
            session,
            events: vec![event.clone()],
            clean_events: vec![event],
            turns: Vec::new(),
            diagnostics: TranscriptDiagnostics::default(),
            malformed_lines: 0,
        });
        app.ensure_rendered(76);
        app.search_match = Some(0);
        let palette = Palette::gruvbox_dark();
        let backend = render(&mut app, &palette, 80, 20);
        let header = find_text(&backend, "USER");
        let cell = backend.buffer().cell(header).unwrap();
        assert_eq!(cell.bg, palette.search_bg);
        assert_eq!(cell.fg, palette.search_fg);
        assert_eq!(
            backend.buffer().cell((79, 19)).unwrap().bg,
            palette.background
        );
        assert_eq!(
            line_style(EventKind::Answer, true, &palette).fg,
            Some(palette.answer)
        );
    }
}
