use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context, Result};

use crate::{
    backends::{claude::ClaudeSource, codex::CodexSource, pi::PiSource},
    model::{SessionSummary, Transcript},
    store::ScanResult,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackendDescriptor {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

pub const CODEX_BACKEND: BackendDescriptor = BackendDescriptor {
    id: "codex",
    label: "Codex",
    description: "OpenAI Codex sessions",
};

pub const PI_BACKEND: BackendDescriptor = BackendDescriptor {
    id: "pi",
    label: "Pi",
    description: "Pi coding agent sessions",
};

pub const CLAUDE_BACKEND: BackendDescriptor = BackendDescriptor {
    id: "claude",
    label: "Claude Code",
    description: "Claude Code sessions",
};

type BackendFactory = fn(&BackendOptions) -> Result<Box<dyn HistoryBackend>>;

#[derive(Clone, Copy)]
struct BackendRegistration {
    descriptor: BackendDescriptor,
    create: BackendFactory,
}

fn create_codex(options: &BackendOptions) -> Result<Box<dyn HistoryBackend>> {
    Ok(Box::new(CodexSource::discover(
        options.codex_home.clone(),
        options.include_archived,
    )?))
}

fn create_pi(options: &BackendOptions) -> Result<Box<dyn HistoryBackend>> {
    Ok(Box::new(PiSource::discover(
        options.pi_home.clone(),
        options.pi_sessions_dir.clone(),
    )?))
}

fn create_claude(options: &BackendOptions) -> Result<Box<dyn HistoryBackend>> {
    Ok(Box::new(ClaudeSource::discover(
        options.claude_home.clone(),
    )?))
}

static BUILTIN_BACKENDS: [BackendRegistration; 3] = [
    BackendRegistration {
        descriptor: CODEX_BACKEND,
        create: create_codex,
    },
    BackendRegistration {
        descriptor: PI_BACKEND,
        create: create_pi,
    },
    BackendRegistration {
        descriptor: CLAUDE_BACKEND,
        create: create_claude,
    },
];

pub fn builtin_backends() -> Vec<BackendDescriptor> {
    BUILTIN_BACKENDS
        .iter()
        .map(|registration| registration.descriptor)
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct BackendOptions {
    pub codex_home: Option<PathBuf>,
    pub pi_home: Option<PathBuf>,
    pub pi_sessions_dir: Option<PathBuf>,
    pub claude_home: Option<PathBuf>,
    pub include_archived: bool,
}

#[derive(Clone, Debug)]
pub struct BackendMetadata {
    pub descriptor: BackendDescriptor,
    /// The directory scanned for session files.
    pub root: PathBuf,
    pub root_label: &'static str,
    /// Backward-compatible or backend-specific path fields for JSON clients.
    pub path_fields: BTreeMap<&'static str, PathBuf>,
}

pub trait HistoryBackend: std::fmt::Debug {
    fn metadata(&self) -> BackendMetadata;
    fn scan(&self) -> Result<ScanResult>;
    fn load_transcript(&self, session: &SessionSummary) -> Result<Transcript>;
}

pub fn backend_descriptor(id: &str) -> Option<BackendDescriptor> {
    BUILTIN_BACKENDS
        .iter()
        .find(|registration| registration.descriptor.id == id)
        .map(|registration| registration.descriptor)
}

pub fn create_backend(id: &str, options: &BackendOptions) -> Result<Box<dyn HistoryBackend>> {
    if let Some(registration) = BUILTIN_BACKENDS
        .iter()
        .find(|registration| registration.descriptor.id == id)
    {
        return (registration.create)(options);
    }

    let choices = BUILTIN_BACKENDS
        .iter()
        .map(|registration| registration.descriptor.id)
        .collect::<Vec<_>>()
        .join(", ");
    anyhow::bail!("unknown backend {id:?}; expected one of: {choices}")
}

pub fn default_machine_backend(options: &BackendOptions) -> Result<Box<dyn HistoryBackend>> {
    create_backend("codex", options).context("initialize default Codex backend")
}
