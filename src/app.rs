use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::{
    backend::{BackendDescriptor, CODEX_BACKEND},
    model::{RenderedTranscript, SearchCandidate, SessionSummary, Transcript, ViewMode, Workspace},
    search,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Screen {
    Backends,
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
    SelectBackend(String),
    DeselectBackend,
    FuzzySearch,
    GlobalFuzzySearch,
    LoadSession(SessionSummary),
    LoadSessionAt(SessionSummary, usize),
    LoadSessionLine(SessionSummary, usize, usize),
    ReloadCatalog,
    ReloadTranscript(SessionSummary),
    Export,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FuzzyTarget {
    Backend(usize),
    Workspace(usize),
    Session(usize),
    TranscriptEvent(usize),
    TranscriptLine {
        event_index: usize,
        line_index: usize,
    },
    GlobalTranscriptLine {
        session_id: String,
        event_index: usize,
        line_index: usize,
    },
    GlobalTranscriptEvent {
        session_id: String,
        event_index: usize,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FuzzyCandidate {
    pub target: FuzzyTarget,
    pub display: String,
    pub search_text: String,
    pub preview: Option<std::sync::Arc<search::TranscriptPreview>>,
    pub preview_line: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FuzzyRequest {
    pub prompt: String,
    pub query: String,
    pub candidates: Vec<FuzzyCandidate>,
}

#[derive(Clone, Debug)]
pub enum AppStatus {
    Info(String),
    Error(String),
}

#[derive(Debug)]
pub struct App {
    pub backends: Vec<BackendDescriptor>,
    pub backend: Option<BackendDescriptor>,
    pub backend_picker: bool,
    pub backend_cursor: usize,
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
    pending_fuzzy_event: Option<(usize, Option<usize>)>,
    pub input: Option<InputState>,
    pub help: bool,
    pub status: Option<AppStatus>,
    pub export_dir: PathBuf,
}

impl App {
    /// Compatibility constructor for callers that already supplied a Codex catalog.
    pub fn new(workspaces: Vec<Workspace>, export_dir: PathBuf, view_mode: ViewMode) -> Self {
        Self::new_selected(CODEX_BACKEND, workspaces, export_dir, view_mode, false)
    }

    pub fn new_picker(
        backends: &[BackendDescriptor],
        export_dir: PathBuf,
        view_mode: ViewMode,
    ) -> Self {
        Self::base(
            backends.to_vec(),
            None,
            true,
            Vec::new(),
            Screen::Backends,
            export_dir,
            view_mode,
        )
    }

    pub fn new_selected(
        backend: BackendDescriptor,
        workspaces: Vec<Workspace>,
        export_dir: PathBuf,
        view_mode: ViewMode,
        backend_picker: bool,
    ) -> Self {
        Self::base(
            vec![backend],
            Some(backend),
            backend_picker,
            workspaces,
            Screen::Workspaces,
            export_dir,
            view_mode,
        )
    }

    fn base(
        backends: Vec<BackendDescriptor>,
        backend: Option<BackendDescriptor>,
        backend_picker: bool,
        workspaces: Vec<Workspace>,
        screen: Screen,
        export_dir: PathBuf,
        view_mode: ViewMode,
    ) -> Self {
        Self {
            backends,
            backend,
            backend_picker,
            backend_cursor: 0,
            workspaces,
            screen,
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
            pending_fuzzy_event: None,
            input: None,
            help: false,
            status: None,
            export_dir,
        }
    }

    pub fn select_backend(&mut self, descriptor: BackendDescriptor, workspaces: Vec<Workspace>) {
        self.backend = Some(descriptor);
        self.workspaces = workspaces;
        self.screen = Screen::Workspaces;
        self.workspace_cursor = 0;
        self.session_cursor = 0;
        self.active_workspace = None;
        self.transcript = None;
        self.workspace_filter.clear();
        self.session_filter.clear();
        self.search_query.clear();
        self.status = None;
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
            let source = self
                .search_match
                .and_then(|index| self.rendered.lines.get(index))
                .and_then(|line| line.source);
            self.rendered = self
                .transcript
                .as_ref()
                .map(|transcript| RenderedTranscript::build(transcript, self.view_mode, width))
                .unwrap_or_default();
            self.clamp_scroll();
            self.search_match = None;
            if let Some((event_index, line_index)) = self.pending_fuzzy_event.take() {
                if let Some(line_index) = line_index {
                    self.select_rendered_line(event_index, line_index);
                } else {
                    self.select_rendered_event(event_index);
                }
            } else if let Some((event_index, line_index)) = source {
                self.select_rendered_line(event_index, line_index);
            }
        }
    }

    pub fn open_transcript(&mut self, transcript: Transcript) {
        self.open_transcript_at(transcript, None);
    }

    pub fn open_transcript_at(&mut self, transcript: Transcript, event_index: Option<usize>) {
        self.transcript = Some(transcript);
        self.screen = Screen::Transcript;
        self.scroll = 0;
        self.search_match = None;
        self.pending_fuzzy_event = event_index.map(|index| (index, None));
        self.rendered = RenderedTranscript::default();
        self.status = None;
    }

    pub fn open_transcript_line(
        &mut self,
        transcript: Transcript,
        event_index: usize,
        line_index: usize,
    ) {
        self.open_transcript(transcript);
        self.pending_fuzzy_event = Some((event_index, Some(line_index)));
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
                return self.go_back();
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
            (_, KeyCode::Char('/')) if self.screen != Screen::Backends => self.begin_input(),
            (_, KeyCode::Char('s')) => return AppAction::FuzzySearch,
            (_, KeyCode::Char('S')) if self.screen == Screen::Backends => {
                return AppAction::FuzzySearch;
            }
            (_, KeyCode::Char('S')) => return AppAction::GlobalFuzzySearch,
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
            (_, KeyCode::Char('r')) if self.screen != Screen::Backends => {
                if self.screen == Screen::Transcript
                    && let Some(transcript) = &self.transcript
                {
                    return AppAction::ReloadTranscript(transcript.session.clone());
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
        self.status = Some(AppStatus::Info(status.into()));
    }

    pub fn set_error(&mut self, error: impl Into<String>) {
        self.status = Some(AppStatus::Error(error.into()));
    }

    pub fn fuzzy_request(&self) -> FuzzyRequest {
        match self.screen {
            Screen::Backends => FuzzyRequest {
                prompt: "Backends".to_owned(),
                query: String::new(),
                candidates: self
                    .backends
                    .iter()
                    .enumerate()
                    .map(|(index, backend)| {
                        let display = format!("{}  ·  {}", backend.label, backend.description);
                        FuzzyCandidate {
                            target: FuzzyTarget::Backend(index),
                            preview: None,
                            preview_line: 1,
                            search_text: format!(
                                "{} {} {}",
                                backend.id, backend.label, backend.description
                            ),
                            display,
                        }
                    })
                    .collect(),
            },
            Screen::Workspaces => FuzzyRequest {
                prompt: "Workspaces".to_owned(),
                query: self.workspace_filter.clone(),
                candidates: self
                    .filtered_workspace_indices()
                    .into_iter()
                    .map(|index| {
                        let workspace = &self.workspaces[index];
                        let display = format!(
                            "{}  ·  {}  ·  {} sessions",
                            workspace.name(),
                            workspace.path,
                            workspace.sessions.len()
                        );
                        FuzzyCandidate {
                            target: FuzzyTarget::Workspace(index),
                            preview: None,
                            preview_line: 1,
                            search_text: display.clone(),
                            display,
                        }
                    })
                    .collect(),
            },
            Screen::Sessions => FuzzyRequest {
                prompt: "Sessions".to_owned(),
                query: self.session_filter.clone(),
                candidates: self
                    .active_workspace_ref()
                    .map(|workspace| {
                        self.filtered_session_indices()
                            .into_iter()
                            .map(|index| {
                                let session = &workspace.sessions[index];
                                let display = format!(
                                    "{}  ·  {}  ·  {}  ·  {}",
                                    session.title(),
                                    session.timestamp_label(),
                                    session.source,
                                    session.id
                                );
                                FuzzyCandidate {
                                    target: FuzzyTarget::Session(index),
                                    preview: None,
                                    preview_line: 1,
                                    search_text: display.clone(),
                                    display,
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            },
            Screen::Transcript => FuzzyRequest {
                prompt: match self.view_mode {
                    ViewMode::Full => "Transcript lines · full",
                    ViewMode::AnswersOnly => "Transcript lines · clean",
                }
                .to_owned(),
                query: self.search_query.clone(),
                candidates: self
                    .transcript
                    .as_ref()
                    .map(|transcript| {
                        search::event_candidates(transcript, self.view_mode)
                            .iter()
                            .flat_map(|candidate| {
                                search::line_hits(candidate)
                                    .into_iter()
                                    .map(|hit| FuzzyCandidate {
                                        target: FuzzyTarget::TranscriptLine {
                                            event_index: candidate.event_index,
                                            line_index: hit.line_index,
                                        },
                                        search_text: hit.display.clone(),
                                        display: hit.display,
                                        preview: Some(hit.preview),
                                        preview_line: hit.preview_line,
                                    })
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            },
        }
    }

    pub fn global_fuzzy_request(&self, candidates: &[SearchCandidate]) -> FuzzyRequest {
        let query = match self.screen {
            Screen::Backends => "",
            Screen::Workspaces => &self.workspace_filter,
            Screen::Sessions => &self.session_filter,
            Screen::Transcript => &self.search_query,
        };
        FuzzyRequest {
            prompt: match self.view_mode {
                ViewMode::Full => "All session lines · full",
                ViewMode::AnswersOnly => "All session lines · clean",
            }
            .to_owned(),
            query: query.to_owned(),
            candidates: candidates
                .iter()
                .flat_map(|candidate| {
                    search::line_hits(candidate)
                        .into_iter()
                        .map(|hit| FuzzyCandidate {
                            target: FuzzyTarget::GlobalTranscriptLine {
                                session_id: candidate.session_id.clone(),
                                event_index: candidate.event_index,
                                line_index: hit.line_index,
                            },
                            search_text: hit.display.clone(),
                            display: hit.display,
                            preview: Some(hit.preview),
                            preview_line: hit.preview_line,
                        })
                })
                .collect(),
        }
    }

    pub fn apply_fuzzy_selection(&mut self, target: FuzzyTarget) -> AppAction {
        match target {
            FuzzyTarget::Backend(index) => self
                .backends
                .get(index)
                .map(|backend| AppAction::SelectBackend(backend.id.to_owned()))
                .unwrap_or(AppAction::None),
            FuzzyTarget::Workspace(index) => {
                if self.workspaces.get(index).is_some() {
                    self.active_workspace = Some(index);
                    self.session_cursor = 0;
                    self.session_filter.clear();
                    self.screen = Screen::Sessions;
                    self.status = None;
                }
                AppAction::None
            }
            FuzzyTarget::Session(index) => self
                .active_workspace_ref()
                .and_then(|workspace| workspace.sessions.get(index))
                .cloned()
                .map(AppAction::LoadSession)
                .unwrap_or(AppAction::None),
            FuzzyTarget::TranscriptLine {
                event_index,
                line_index,
            } => {
                self.select_rendered_line(event_index, line_index);
                AppAction::None
            }
            FuzzyTarget::GlobalTranscriptLine {
                session_id,
                event_index,
                line_index,
            } => {
                match self.apply_fuzzy_selection(FuzzyTarget::GlobalTranscriptEvent {
                    session_id,
                    event_index,
                }) {
                    AppAction::LoadSessionAt(session, _) => {
                        AppAction::LoadSessionLine(session, event_index, line_index)
                    }
                    other => other,
                }
            }
            FuzzyTarget::TranscriptEvent(event_index) => {
                self.select_rendered_event(event_index);
                AppAction::None
            }
            FuzzyTarget::GlobalTranscriptEvent {
                session_id,
                event_index,
            } => {
                let found =
                    self.workspaces
                        .iter()
                        .enumerate()
                        .find_map(|(workspace_index, workspace)| {
                            workspace
                                .sessions
                                .iter()
                                .find(|session| session.id == session_id)
                                .cloned()
                                .map(|session| (workspace_index, session))
                        });
                if let Some((workspace_index, session)) = found {
                    self.active_workspace = Some(workspace_index);
                    AppAction::LoadSessionAt(session, event_index)
                } else {
                    AppAction::None
                }
            }
        }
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
            Screen::Backends => return,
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
            Screen::Backends => {}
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
            Screen::Backends => self
                .backends
                .get(self.backend_cursor)
                .map(|backend| AppAction::SelectBackend(backend.id.to_owned()))
                .unwrap_or(AppAction::None),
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

    fn go_back(&mut self) -> AppAction {
        self.status = None;
        match self.screen {
            Screen::Backends => AppAction::None,
            Screen::Workspaces if self.backend_picker => {
                self.backend = None;
                self.workspaces.clear();
                self.active_workspace = None;
                self.screen = Screen::Backends;
                AppAction::DeselectBackend
            }
            Screen::Workspaces => AppAction::None,
            Screen::Sessions => {
                self.screen = Screen::Workspaces;
                self.active_workspace = None;
                AppAction::None
            }
            Screen::Transcript => {
                self.screen = Screen::Sessions;
                self.transcript = None;
                self.rendered = RenderedTranscript::default();
                self.scroll = 0;
                AppAction::None
            }
        }
    }

    fn move_up(&mut self, amount: usize) {
        match self.screen {
            Screen::Backends => self.backend_cursor = self.backend_cursor.saturating_sub(amount),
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
            Screen::Backends => {
                let maximum = self.backends.len().saturating_sub(1);
                self.backend_cursor = self.backend_cursor.saturating_add(amount).min(maximum);
            }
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
            Screen::Backends => self.backend_cursor = 0,
            Screen::Workspaces => self.workspace_cursor = 0,
            Screen::Sessions => self.session_cursor = 0,
            Screen::Transcript => self.scroll = 0,
        }
    }

    fn go_end(&mut self) {
        match self.screen {
            Screen::Backends => self.backend_cursor = self.backends.len().saturating_sub(1),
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
        self.backend_cursor = self
            .backend_cursor
            .min(self.backends.len().saturating_sub(1));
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

    fn select_rendered_line(&mut self, event_index: usize, line_index: usize) {
        if let Some(index) = self
            .rendered
            .lines
            .iter()
            .position(|line| line.source == Some((event_index, line_index)))
        {
            self.search_match = Some(index);
            self.scroll = index.saturating_sub(self.viewport_height / 3);
            self.clamp_scroll();
            self.set_status(format!(
                "Message {} · line {}",
                event_index + 1,
                line_index + 1
            ));
        }
    }

    fn select_rendered_event(&mut self, event_index: usize) {
        let header = self
            .rendered
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.header)
            .nth(event_index)
            .map(|(index, _)| index);
        if let Some(header) = header {
            self.scroll = header.saturating_sub(1);
            self.clamp_scroll();
            self.search_match = Some(header);
            self.set_status(format!(
                "Selected event {} of {}",
                event_index + 1,
                self.rendered
                    .lines
                    .iter()
                    .filter(|line| line.header)
                    .count()
            ));
        }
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
                self.set_status(format!("Match at line {} of {}", index + 1, length));
                return;
            }
        }
        self.set_status(format!("No match for “{}”", self.search_query));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        EventKind, SessionSummary, TranscriptDiagnostics, TranscriptEvent, Workspace,
    };

    fn workspace(path: &str) -> Workspace {
        Workspace {
            path: path.to_owned(),
            sessions: Vec::new(),
            updated_at_ms: 0,
        }
    }

    fn event(sequence: usize, kind: EventKind, text: &str) -> TranscriptEvent {
        TranscriptEvent {
            sequence,
            timestamp: None,
            turn_id: None,
            kind,
            title: None,
            text: text.to_owned(),
            clean_text: None,
        }
    }

    #[test]
    fn backend_picker_selects_before_catalog_and_back_returns_only_for_unspecified_backend() {
        let backends = crate::backend::builtin_backends();
        let mut picker = App::new_picker(&backends, PathBuf::new(), ViewMode::AnswersOnly);
        assert_eq!(picker.screen, Screen::Backends);
        assert!(picker.workspaces.is_empty());
        assert!(picker.backend.is_none());
        assert!(matches!(
            picker.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            AppAction::SelectBackend(ref id) if id == "codex"
        ));

        picker.select_backend(backends[0], vec![workspace("/work/picked")]);
        assert_eq!(picker.screen, Screen::Workspaces);
        assert_eq!(picker.backend, Some(backends[0]));
        assert!(matches!(
            picker.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)),
            AppAction::ReloadCatalog
        ));
        assert!(matches!(
            picker.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            AppAction::DeselectBackend
        ));
        assert_eq!(picker.screen, Screen::Backends);
        assert!(picker.workspaces.is_empty());

        let mut explicit = App::new_selected(
            backends[1],
            vec![workspace("/work/explicit")],
            PathBuf::new(),
            ViewMode::AnswersOnly,
            false,
        );
        assert!(matches!(
            explicit.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            AppAction::None
        ));
        assert_eq!(explicit.screen, Screen::Workspaces);
        assert_eq!(explicit.backend, Some(backends[1]));
    }

    #[test]
    fn backend_picker_fuzzy_candidates_come_from_the_registry() {
        let backends = crate::backend::builtin_backends();
        let mut app = App::new_picker(&backends, PathBuf::new(), ViewMode::AnswersOnly);
        let request = app.fuzzy_request();
        assert_eq!(request.prompt, "Backends");
        assert_eq!(request.candidates.len(), 3);
        assert!(request.candidates[1].search_text.contains("Pi"));
        assert!(matches!(
            app.apply_fuzzy_selection(FuzzyTarget::Backend(1)),
            AppAction::SelectBackend(ref id) if id == "pi"
        ));
    }

    #[test]
    fn scoped_fuzzy_workspace_candidates_respect_the_active_filter() {
        let mut app = App::new(
            vec![workspace("/work/alpha"), workspace("/work/beta")],
            PathBuf::new(),
            ViewMode::AnswersOnly,
        );
        app.workspace_filter = "alpha".to_owned();

        let request = app.fuzzy_request();
        assert_eq!(request.query, "alpha");
        assert_eq!(request.candidates.len(), 1);
        assert_eq!(request.candidates[0].target, FuzzyTarget::Workspace(0));
        assert!(request.candidates[0].search_text.contains("/work/alpha"));
        assert!(matches!(
            app.handle_key(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT)),
            AppAction::GlobalFuzzySearch
        ));
    }

    #[test]
    fn transcript_fuzzy_candidates_follow_clean_and_full_modes() {
        let session = SessionSummary {
            id: "session".to_owned(),
            path: PathBuf::from("session.jsonl"),
            workspace: "/work/alpha".to_owned(),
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
            prompts: Vec::new(),
        };
        let user = event(0, EventKind::User, "human prompt");
        let tool = event(1, EventKind::ToolCall, "hidden tool input");
        let transcript = Transcript {
            session,
            events: vec![user.clone(), tool],
            clean_events: vec![user],
            turns: Vec::new(),
            diagnostics: TranscriptDiagnostics::default(),
            malformed_lines: 0,
        };
        let mut app = App::new(Vec::new(), PathBuf::new(), ViewMode::AnswersOnly);
        app.open_transcript(transcript);

        assert_eq!(app.fuzzy_request().candidates.len(), 1);
        app.view_mode = ViewMode::Full;
        assert_eq!(app.fuzzy_request().candidates.len(), 2);
        assert!(
            app.fuzzy_request().candidates[1]
                .search_text
                .contains("hidden tool input")
        );
    }
}
