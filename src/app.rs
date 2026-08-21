use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::model::{RenderedTranscript, SessionSummary, Transcript, ViewMode, Workspace};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Screen {
    Workspaces,
    Sessions,
    Transcript,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputPurpose {
    WorkspaceFilter,
    SessionFilter,
    TranscriptSearch,
}

#[derive(Clone, Debug)]
pub struct InputState {
    pub purpose: InputPurpose,
    pub value: String,
    original: String,
}

#[derive(Clone, Debug)]
pub enum AppAction {
    None,
    Quit,
    LoadSession(SessionSummary),
    ReloadCatalog,
    ReloadTranscript(SessionSummary),
    Export,
}

#[derive(Debug)]
pub struct App {
    pub workspaces: Vec<Workspace>,
    pub screen: Screen,
    pub workspace_cursor: usize,
    pub session_cursor: usize,
    pub active_workspace: Option<usize>,
    pub transcript: Option<Transcript>,
    pub view_mode: ViewMode,
    pub scroll: usize,
    pub viewport_height: usize,
    pub rendered: RenderedTranscript,
    pub workspace_filter: String,
    pub session_filter: String,
    pub search_query: String,
    pub search_match: Option<usize>,
    pub input: Option<InputState>,
    pub help: bool,
    pub status: Option<String>,
    pub export_dir: PathBuf,
}

impl App {
    pub fn new(workspaces: Vec<Workspace>, export_dir: PathBuf, view_mode: ViewMode) -> Self {
        Self {
            workspaces,
            screen: Screen::Workspaces,
            workspace_cursor: 0,
            session_cursor: 0,
            active_workspace: None,
            transcript: None,
            view_mode,
            scroll: 0,
            viewport_height: 1,
            rendered: RenderedTranscript::default(),
            workspace_filter: String::new(),
            session_filter: String::new(),
            search_query: String::new(),
            search_match: None,
            input: None,
            help: false,
            status: None,
            export_dir,
        }
    }

    pub fn filtered_workspace_indices(&self) -> Vec<usize> {
        let query = self.workspace_filter.to_lowercase();
        self.workspaces
            .iter()
            .enumerate()
            .filter(|(_, workspace)| {
                query.is_empty()
                    || workspace.path.to_lowercase().contains(&query)
                    || workspace.name().to_lowercase().contains(&query)
            })
            .map(|(index, _)| index)
            .collect()
    }

    pub fn filtered_session_indices(&self) -> Vec<usize> {
        let Some(workspace) = self
            .active_workspace
            .and_then(|index| self.workspaces.get(index))
        else {
            return Vec::new();
        };
        let query = self.session_filter.to_lowercase();
        workspace
            .sessions
            .iter()
            .enumerate()
            .filter(|(_, session)| {
                query.is_empty()
                    || session.title().to_lowercase().contains(&query)
                    || session.id.to_lowercase().contains(&query)
                    || session.source.to_lowercase().contains(&query)
            })
            .map(|(index, _)| index)
            .collect()
    }

    pub fn selected_workspace(&self) -> Option<&Workspace> {
        let indices = self.filtered_workspace_indices();
        indices
            .get(self.workspace_cursor)
            .and_then(|index| self.workspaces.get(*index))
    }

    pub fn selected_session(&self) -> Option<&SessionSummary> {
        let workspace = self
            .active_workspace
            .and_then(|index| self.workspaces.get(index))?;
        let indices = self.filtered_session_indices();
        indices
            .get(self.session_cursor)
            .and_then(|index| workspace.sessions.get(*index))
    }

    pub fn active_workspace_ref(&self) -> Option<&Workspace> {
        self.active_workspace
            .and_then(|index| self.workspaces.get(index))
    }

    pub fn ensure_rendered(&mut self, width: usize) {
        let rebuild = self.rendered.width != width || self.rendered.mode != self.view_mode;
        if rebuild {
            self.rendered = self
                .transcript
                .as_ref()
                .map(|transcript| RenderedTranscript::build(transcript, self.view_mode, width))
                .unwrap_or_default();
            self.clamp_scroll();
            self.search_match = None;
        }
    }

    pub fn open_transcript(&mut self, transcript: Transcript) {
        self.transcript = Some(transcript);
        self.screen = Screen::Transcript;
        self.scroll = 0;
        self.search_match = None;
        self.rendered = RenderedTranscript::default();
        self.status = None;
    }

    pub fn replace_catalog(&mut self, workspaces: Vec<Workspace>) {
        let active_path = self
            .active_workspace_ref()
            .map(|workspace| workspace.path.clone());
        self.workspaces = workspaces;
        self.active_workspace = active_path.and_then(|path| {
            self.workspaces
                .iter()
                .position(|workspace| workspace.path == path)
        });
        if self.screen == Screen::Sessions && self.active_workspace.is_none() {
            self.screen = Screen::Workspaces;
        }
        self.clamp_list_cursor();
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> AppAction {
        if self.help {
            self.help = false;
            return AppAction::None;
        }
        if self.input.is_some() {
            return self.handle_input_key(key);
        }

        match (key.modifiers, key.code) {
            (KeyModifiers::CONTROL, KeyCode::Char('c')) => return AppAction::Quit,
            (_, KeyCode::Char('q')) => return AppAction::Quit,
            (_, KeyCode::Char('?')) => self.help = true,
            (_, KeyCode::Esc | KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h')) => {
                self.go_back()
            }
            (_, KeyCode::Enter | KeyCode::Right | KeyCode::Char('l')) => {
                return self.open_selected();
            }
            (_, KeyCode::Up | KeyCode::Char('k')) => self.move_up(1),
            (_, KeyCode::Down | KeyCode::Char('j')) => self.move_down(1),
            (_, KeyCode::PageUp) => self.move_up(self.viewport_height.saturating_sub(2).max(1)),
            (_, KeyCode::PageDown | KeyCode::Char(' ')) => {
                self.move_down(self.viewport_height.saturating_sub(2).max(1))
            }
            (_, KeyCode::Home | KeyCode::Char('g')) => self.go_home(),
            (_, KeyCode::End | KeyCode::Char('G')) => self.go_end(),
            (_, KeyCode::Char('/')) => self.begin_input(),
            (_, KeyCode::Char('c')) => self.clear_query(),
            (_, KeyCode::Char('v') | KeyCode::Char('f')) if self.screen == Screen::Transcript => {
                self.view_mode.toggle();
                self.rendered = RenderedTranscript::default();
                self.scroll = 0;
                self.search_match = None;
            }
            (_, KeyCode::Char('n')) if self.screen == Screen::Transcript => self.search(false),
            (_, KeyCode::Char('N')) if self.screen == Screen::Transcript => self.search(true),
            (_, KeyCode::Char('e')) if self.screen == Screen::Transcript => {
                return AppAction::Export;
            }
            (_, KeyCode::Char('r')) => {
                if self.screen == Screen::Transcript {
                    if let Some(transcript) = &self.transcript {
                        return AppAction::ReloadTranscript(transcript.session.clone());
                    }
                }
                return AppAction::ReloadCatalog;
            }
            _ => {}
        }
        AppAction::None
    }

    pub fn insert_paste(&mut self, text: &str) {
        if let Some(input) = &mut self.input {
            input.value.push_str(text);
            self.sync_input_value();
        }
    }

    pub fn set_status(&mut self, status: impl Into<String>) {
        self.status = Some(status.into());
    }

    fn handle_input_key(&mut self, key: KeyEvent) -> AppAction {
        match (key.modifiers, key.code) {
            (_, KeyCode::Esc) => {
                let input = self.input.take().expect("input exists");
                self.set_query(input.purpose, input.original);
                self.clamp_list_cursor();
            }
            (_, KeyCode::Enter) => {
                let purpose = self.input.as_ref().expect("input exists").purpose;
                self.input = None;
                self.clamp_list_cursor();
                if purpose == InputPurpose::TranscriptSearch {
                    self.search(false);
                }
            }
            (KeyModifiers::CONTROL, KeyCode::Char('u')) => {
                self.input.as_mut().expect("input exists").value.clear();
                self.sync_input_value();
            }
            (_, KeyCode::Backspace) => {
                self.input.as_mut().expect("input exists").value.pop();
                self.sync_input_value();
            }
            (_, KeyCode::Char(character)) => {
                self.input
                    .as_mut()
                    .expect("input exists")
                    .value
                    .push(character);
                self.sync_input_value();
            }
            _ => {}
        }
        AppAction::None
    }

    fn begin_input(&mut self) {
        let purpose = match self.screen {
            Screen::Workspaces => InputPurpose::WorkspaceFilter,
            Screen::Sessions => InputPurpose::SessionFilter,
            Screen::Transcript => InputPurpose::TranscriptSearch,
        };
        let value = self.query(purpose).to_owned();
        self.input = Some(InputState {
            purpose,
            value: value.clone(),
            original: value,
        });
    }

    fn sync_input_value(&mut self) {
        if let Some(input) = &self.input {
            self.set_query(input.purpose, input.value.clone());
            self.clamp_list_cursor();
        }
    }

    fn query(&self, purpose: InputPurpose) -> &str {
        match purpose {
            InputPurpose::WorkspaceFilter => &self.workspace_filter,
            InputPurpose::SessionFilter => &self.session_filter,
            InputPurpose::TranscriptSearch => &self.search_query,
        }
    }

    fn set_query(&mut self, purpose: InputPurpose, value: String) {
        match purpose {
            InputPurpose::WorkspaceFilter => self.workspace_filter = value,
            InputPurpose::SessionFilter => self.session_filter = value,
            InputPurpose::TranscriptSearch => self.search_query = value,
        }
    }

    fn clear_query(&mut self) {
        match self.screen {
            Screen::Workspaces => self.workspace_filter.clear(),
            Screen::Sessions => self.session_filter.clear(),
            Screen::Transcript => {
                self.search_query.clear();
                self.search_match = None;
            }
        }
        self.clamp_list_cursor();
    }

    fn open_selected(&mut self) -> AppAction {
        match self.screen {
            Screen::Workspaces => {
                let indices = self.filtered_workspace_indices();
                if let Some(index) = indices.get(self.workspace_cursor).copied() {
                    self.active_workspace = Some(index);
                    self.session_cursor = 0;
                    self.session_filter.clear();
                    self.screen = Screen::Sessions;
                }
                AppAction::None
            }
            Screen::Sessions => self
                .selected_session()
                .cloned()
                .map(AppAction::LoadSession)
                .unwrap_or(AppAction::None),
            Screen::Transcript => AppAction::None,
        }
    }

    fn go_back(&mut self) {
        self.status = None;
        match self.screen {
            Screen::Workspaces => {}
            Screen::Sessions => {
                self.screen = Screen::Workspaces;
                self.active_workspace = None;
            }
            Screen::Transcript => {
                self.screen = Screen::Sessions;
                self.transcript = None;
                self.rendered = RenderedTranscript::default();
                self.scroll = 0;
            }
        }
    }

    fn move_up(&mut self, amount: usize) {
        match self.screen {
            Screen::Workspaces => {
                self.workspace_cursor = self.workspace_cursor.saturating_sub(amount)
            }
            Screen::Sessions => self.session_cursor = self.session_cursor.saturating_sub(amount),
            Screen::Transcript => {
                self.scroll = self.scroll.saturating_sub(amount);
                self.search_match = None;
            }
        }
    }

    fn move_down(&mut self, amount: usize) {
        match self.screen {
            Screen::Workspaces => {
                let maximum = self.filtered_workspace_indices().len().saturating_sub(1);
                self.workspace_cursor = self.workspace_cursor.saturating_add(amount).min(maximum);
            }
            Screen::Sessions => {
                let maximum = self.filtered_session_indices().len().saturating_sub(1);
                self.session_cursor = self.session_cursor.saturating_add(amount).min(maximum);
            }
            Screen::Transcript => {
                self.scroll = self.scroll.saturating_add(amount);
                self.clamp_scroll();
                self.search_match = None;
            }
        }
    }

    fn go_home(&mut self) {
        match self.screen {
            Screen::Workspaces => self.workspace_cursor = 0,
            Screen::Sessions => self.session_cursor = 0,
            Screen::Transcript => self.scroll = 0,
        }
    }

    fn go_end(&mut self) {
        match self.screen {
            Screen::Workspaces => {
                self.workspace_cursor = self.filtered_workspace_indices().len().saturating_sub(1)
            }
            Screen::Sessions => {
                self.session_cursor = self.filtered_session_indices().len().saturating_sub(1)
            }
            Screen::Transcript => {
                self.scroll = self
                    .rendered
                    .lines
                    .len()
                    .saturating_sub(self.viewport_height)
            }
        }
    }

    fn clamp_list_cursor(&mut self) {
        self.workspace_cursor = self
            .workspace_cursor
            .min(self.filtered_workspace_indices().len().saturating_sub(1));
        self.session_cursor = self
            .session_cursor
            .min(self.filtered_session_indices().len().saturating_sub(1));
    }

    fn clamp_scroll(&mut self) {
        self.scroll = self.scroll.min(
            self.rendered
                .lines
                .len()
                .saturating_sub(self.viewport_height),
        );
    }

    fn search(&mut self, backwards: bool) {
        if self.search_query.is_empty() || self.rendered.lines.is_empty() {
            return;
        }
        let query = self.search_query.to_lowercase();
        let length = self.rendered.lines.len();
        let start = self.search_match.unwrap_or(self.scroll);
        for offset in 1..=length {
            let index = if backwards {
                (start + length - (offset % length)) % length
            } else {
                (start + offset) % length
            };
            if self.rendered.lines[index]
                .text
                .to_lowercase()
                .contains(&query)
            {
                self.search_match = Some(index);
                self.scroll = index.saturating_sub(1);
                self.clamp_scroll();
                self.status = Some(format!("Match at line {} of {}", index + 1, length));
                return;
            }
        }
        self.status = Some(format!("No match for “{}”", self.search_query));
    }
}
