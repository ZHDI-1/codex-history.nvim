use std::path::Path;

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Margin, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap},
};

use crate::{
    app::{App, InputPurpose, Screen},
    model::{EventKind, ViewMode, human_bytes, one_line},
};

const ACCENT: Color = Color::Rgb(104, 200, 255);
const MUTED: Color = Color::Rgb(125, 135, 150);
const PANEL: Color = Color::Rgb(28, 33, 43);
const SELECTED: Color = Color::Rgb(45, 57, 75);

pub fn draw(frame: &mut Frame<'_>, app: &mut App) {
    let area = frame.area();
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

    draw_header(frame, app, chunks[0]);
    match app.screen {
        Screen::Backends => draw_backends(frame, app, chunks[1]),
        Screen::Workspaces => draw_workspaces(frame, app, chunks[1]),
        Screen::Sessions => draw_sessions(frame, app, chunks[1]),
        Screen::Transcript => draw_transcript(frame, app, chunks[1]),
    }
    draw_footer(frame, app, chunks[2]);

    if app.help {
        draw_help(frame, area);
    }
}

fn draw_header(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let brand = app
        .backend
        .map(|backend| format!(" {} HISTORY ", backend.label.to_uppercase()))
        .unwrap_or_else(|| " SESSION HISTORY ".to_owned());
    let mut spans = vec![Span::styled(
        brand,
        Style::default().fg(Color::Black).bg(ACCENT).bold(),
    )];
    spans.push(Span::raw("  "));
    spans.push(Span::styled(
        if app.screen == Screen::Backends {
            "Backends"
        } else {
            "Workspaces"
        },
        Style::default().fg(Color::White),
    ));
    if let Some(workspace) = app.active_workspace_ref() {
        spans.push(Span::styled("  /  ", Style::default().fg(MUTED)));
        spans.push(Span::styled(
            workspace.name(),
            Style::default().fg(Color::White),
        ));
    }
    if let Some(transcript) = &app.transcript {
        spans.push(Span::styled("  /  ", Style::default().fg(MUTED)));
        spans.push(Span::styled(
            one_line(&transcript.session.title(), 45),
            Style::default().fg(Color::White),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans))
            .block(
                Block::default()
                    .borders(Borders::BOTTOM)
                    .border_style(Style::default().fg(PANEL)),
            )
            .alignment(Alignment::Left),
        area,
    );
}

fn draw_workspaces(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let columns = detail_columns(area);
    let indices = app.filtered_workspace_indices();
    let items = indices
        .iter()
        .map(|index| {
            let workspace = &app.workspaces[*index];
            ListItem::new(vec![
                Line::from(vec![
                    Span::styled(workspace.name(), Style::default().fg(Color::White).bold()),
                    Span::styled(
                        format!("  {} sessions", workspace.sessions.len()),
                        Style::default().fg(ACCENT),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(short_path(&workspace.path), Style::default().fg(MUTED)),
                    Span::styled(
                        format!("  ·  {}", workspace.updated_label()),
                        Style::default().fg(MUTED),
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
        .block(panel(title))
        .highlight_style(Style::default().bg(SELECTED))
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
                    Line::styled(workspace.name(), Style::default().fg(ACCENT).bold()),
                    Line::raw(""),
                    Line::styled("PATH", Style::default().fg(MUTED).bold()),
                    Line::raw(workspace.path.clone()),
                    Line::raw(""),
                    Line::styled("ACTIVITY", Style::default().fg(MUTED).bold()),
                    Line::raw(format!("{} sessions", workspace.sessions.len())),
                    Line::raw(format!("{} user prompts", workspace.prompt_count())),
                    Line::raw(format!("Latest: {}", workspace.updated_label())),
                    Line::raw(""),
                    Line::styled("ENTER", Style::default().fg(ACCENT).bold()),
                    Line::raw("Browse sessions in this workspace"),
                ])
            },
        );
        frame.render_widget(
            Paragraph::new(detail)
                .block(panel(" Details "))
                .wrap(Wrap { trim: false }),
            columns[1],
        );
    }
}

fn draw_sessions(frame: &mut Frame<'_>, app: &App, area: Rect) {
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
                            Style::default().fg(Color::White).bold(),
                        )]),
                        Line::from(vec![
                            Span::styled(session.timestamp_label(), Style::default().fg(MUTED)),
                            Span::styled(format!("  {badge}"), Style::default().fg(ACCENT).bold()),
                            Span::styled(
                                format!(
                                    "  {} prompts  ·  {}",
                                    session.prompts.len(),
                                    human_bytes(session.size_bytes)
                                ),
                                Style::default().fg(MUTED),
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
        .block(panel(title))
        .highlight_style(Style::default().bg(SELECTED))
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
                    Line::styled(session.title(), Style::default().fg(ACCENT).bold()),
                    Line::raw(""),
                    Line::styled("SESSION", Style::default().fg(MUTED).bold()),
                    Line::raw(format!("ID: {}", session.id)),
                    Line::raw(format!("Started: {}", session.timestamp_label())),
                    Line::raw(format!("Source: {}", session.source)),
                    Line::raw(format!(
                        "Agent: {}",
                        session.agent_path.as_deref().unwrap_or("primary")
                    )),
                    Line::raw(format!(
                        "Codex: {}",
                        session.cli_version.as_deref().unwrap_or("unknown")
                    )),
                    Line::raw(format!("Size: {}", human_bytes(session.size_bytes))),
                    Line::raw(""),
                    Line::styled("ENTER", Style::default().fg(ACCENT).bold()),
                    Line::raw("Open the transcript"),
                ])
            },
        );
        frame.render_widget(
            Paragraph::new(detail)
                .block(panel(" Details "))
                .wrap(Wrap { trim: false }),
            columns[1],
        );
    }
}

fn draw_transcript(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let mode = match app.view_mode {
        ViewMode::Full => " FULL TRANSCRIPT ",
        ViewMode::AnswersOnly => " HUMAN TURNS + ANSWERS / STATUS ",
    };
    let counts = app.transcript.as_ref().map(|transcript| {
        let diagnostics = &transcript.diagnostics;
        let mut parts = vec![
            format!("{} human turns", transcript.turns.len()),
            format!("{} final answers", transcript.answer_count()),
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
        .border_style(Style::default().fg(PANEL))
        .title(Span::styled(
            mode,
            Style::default().fg(Color::Black).bg(ACCENT).bold(),
        ))
        .title_bottom(
            Line::styled(counts.unwrap_or_default(), Style::default().fg(MUTED)).right_aligned(),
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
                .fg(MUTED),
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
            let mut style = line_style(line.kind, line.header);
            if app.search_match == Some(absolute) {
                style = style.bg(Color::Rgb(80, 65, 20)).fg(Color::White);
            }
            Line::styled(line.text.clone(), style)
        })
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_footer(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let content = if let Some(input) = &app.input {
        let label = match input.purpose {
            InputPurpose::WorkspaceFilter | InputPurpose::SessionFilter => "Filter",
            InputPurpose::TranscriptSearch => "Search",
        };
        Line::from(vec![
            Span::styled(format!(" {label}: "), Style::default().fg(ACCENT).bold()),
            Span::styled(
                format!("{}█", input.value),
                Style::default().fg(Color::White),
            ),
            Span::styled(
                "  Enter apply · Esc cancel · Ctrl+U clear",
                Style::default().fg(MUTED),
            ),
        ])
    } else if let Some(status) = &app.status {
        Line::from(vec![
            Span::styled(
                " INFO ",
                Style::default().fg(Color::Black).bg(ACCENT).bold(),
            ),
            Span::raw(format!(" {status}")),
        ])
    } else {
        let hints = match app.screen {
            Screen::Workspaces | Screen::Sessions => {
                " ↑↓/jk move   Enter open   / filter   s/S scoped/global fzf   r refresh   ? help   q quit"
            }
            Screen::Transcript => {
                " ↑↓/jk scroll   v view   / search   s/S scoped/global fzf   n next   e export   ? help"
            }
        };
        Line::styled(hints, Style::default().fg(MUTED))
    };
    frame.render_widget(
        Paragraph::new(content).block(
            Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(PANEL)),
        ),
        area,
    );
}

fn draw_help(frame: &mut Frame<'_>, area: Rect) {
    let popup = centered_rect(70, 72, area);
    frame.render_widget(Clear, popup);
    let text = Text::from(vec![
        Line::styled("Navigation", Style::default().fg(ACCENT).bold()),
        Line::raw("  ↑/↓ or j/k        Move or scroll"),
        Line::raw("  Enter or l         Open selection"),
        Line::raw("  Esc or h           Go back"),
        Line::raw("  PgUp/PgDn, g/G     Page, top, bottom"),
        Line::raw(""),
        Line::styled("Find and view", Style::default().fg(ACCENT).bold()),
        Line::raw("  /                  Filter lists or search transcript"),
        Line::raw("  s                  Fuzzy-pick within the current filtered scope"),
        Line::raw("  S                  Fuzzy-search events across every session"),
        Line::raw("  n / N              Next / previous transcript match"),
        Line::raw("  c                  Clear active filter/search"),
        Line::raw("  v or f             Toggle full / clean-turn view"),
        Line::raw(""),
        Line::styled("Session actions", Style::default().fg(ACCENT).bold()),
        Line::raw("  e                  Export human turns and interrupted status"),
        Line::raw("  r                  Refresh catalog or reload transcript"),
        Line::raw("  q / Ctrl+C         Quit"),
        Line::raw(""),
        Line::styled("Press any key to close", Style::default().fg(MUTED)),
    ]);
    frame.render_widget(
        Paragraph::new(text)
            .block(
                Block::default()
                    .title(" Help ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(ACCENT))
                    .padding(Padding::uniform(1)),
            )
            .wrap(Wrap { trim: false }),
        popup,
    );
}

fn panel<'a>(title: impl Into<Line<'a>>) -> Block<'a> {
    Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(PANEL))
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

fn line_style(kind: EventKind, header: bool) -> Style {
    if !header {
        return match kind {
            EventKind::Developer | EventKind::System => Style::default().fg(MUTED),
            EventKind::Reasoning => Style::default().fg(Color::Rgb(185, 160, 215)),
            EventKind::ToolCall | EventKind::ToolResult => {
                Style::default().fg(Color::Rgb(170, 180, 190))
            }
            _ => Style::default().fg(Color::White),
        };
    }
    let color = match kind {
        EventKind::User => Color::Rgb(255, 205, 105),
        EventKind::Answer => Color::Rgb(115, 225, 165),
        EventKind::Commentary => ACCENT,
        EventKind::Reasoning => Color::Rgb(195, 145, 235),
        EventKind::ToolCall => Color::Rgb(110, 195, 240),
        EventKind::ToolResult => Color::Rgb(155, 170, 185),
        EventKind::Developer | EventKind::System => MUTED,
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
