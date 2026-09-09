use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context, Result};

use crate::{
    backends::{codex::CodexSource, pi::PiSource},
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

static BUILTIN_BACKENDS: [BackendDescriptor; 2] = [CODEX_BACKEND, PI_BACKEND];

pub fn builtin_backends() -> &'static [BackendDescriptor] {
    &BUILTIN_BACKENDS
}

#[derive(Clone, Debug, Default)]
pub struct BackendOptions {
    pub codex_home: Option<PathBuf>,
    pub pi_home: Option<PathBuf>,
    pub pi_sessions_dir: Option<PathBuf>,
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
    builtin_backends()
        .iter()
        .copied()
        .find(|descriptor| descriptor.id == id)
}

pub fn create_backend(id: &str, options: &BackendOptions) -> Result<Box<dyn HistoryBackend>> {
    match id {
        "codex" => Ok(Box::new(CodexSource::discover(
            options.codex_home.clone(),
            options.include_archived,
        )?)),
        "pi" => Ok(Box::new(PiSource::discover(
            options.pi_home.clone(),
            options.pi_sessions_dir.clone(),
        )?)),
        _ => {
            let choices = builtin_backends()
                .iter()
                .map(|descriptor| descriptor.id)
                .collect::<Vec<_>>()
                .join(", ");
            anyhow::bail!("unknown backend {id:?}; expected one of: {choices}")
        }
    }
}

pub fn default_machine_backend(options: &BackendOptions) -> Result<Box<dyn HistoryBackend>> {
    create_backend("codex", options).context("initialize default Codex backend")
}
