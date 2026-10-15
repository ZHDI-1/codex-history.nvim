use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    rc::Rc,
    time::UNIX_EPOCH,
};

use anyhow::{Context, Result};
use chrono::DateTime;
use serde_json::Value;
use walkdir::WalkDir;

use crate::{
    backend::{BackendMetadata, CLAUDE_BACKEND, HistoryBackend},
    model::{
        ConversationTurn, EventKind, IndexedPrompt, ReplyKind, SessionSummary, Transcript,
        TranscriptDiagnostics, TranscriptEvent, TurnOutcome,
    },
    store::{self, ScanResult},
};

const INTERRUPT_MARKER: &str = "[Request interrupted by user";

#[derive(Clone, Debug)]
pub struct ClaudeSource {
    /// Claude Code's config directory (not the projects directory).
    pub home: PathBuf,
}

impl ClaudeSource {
    pub fn discover(override_home: Option<PathBuf>) -> Result<Self> {
        let home = override_home
            .or_else(|| {
                std::env::var_os("CLAUDE_CONFIG_DIR")
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| dirs::home_dir().map(|home| home.join(".claude")))
            .context("could not determine the Claude Code config directory; pass --claude-home")?;
        Ok(Self { home })
    }

    pub fn projects_dir(&self) -> PathBuf {
        self.home.join("projects")
    }
}

impl HistoryBackend for ClaudeSource {
    fn metadata(&self) -> BackendMetadata {
        BackendMetadata {
            descriptor: CLAUDE_BACKEND,
            root: self.projects_dir(),
            root_label: "Claude Code projects directory",
            path_fields: [
                ("claude_home", self.home.clone()),
                ("claude_projects_dir", self.projects_dir()),
            ]
            .into_iter()
            .collect(),
        }
    }

    fn scan(&self) -> Result<ScanResult> {
        scan(self)
    }

    fn load_transcript(&self, session: &SessionSummary) -> Result<Transcript> {
        load_transcript(session)
    }
}

#[derive(Debug)]
struct Record {
    uuid: String,
    /// parentUuid, or logicalParentUuid when a compact_boundary cut the link.
    parent: Option<String>,
    timestamp: Option<String>,
    value: Value,
}

#[derive(Debug)]
struct ParsedFile {
    path: PathBuf,
    session_id: String,
    records: Vec<Record>,
    by_uuid: HashMap<String, usize>,
    children: HashMap<String, Vec<usize>>,
    forked_from: Option<String>,
    cwd: Option<String>,
    version: Option<String>,
    entrypoint: Option<String>,
    custom_title: Option<String>,
    ai_title: Option<String>,
    /// First timestamp of a record written by this session rather than
    /// copied from the session it was branched from.
    own_timestamp: Option<String>,
    first_timestamp: Option<String>,
    malformed_lines: usize,
    duplicate_uuids: usize,
}

impl ParsedFile {
    fn children_of(&self, uuid: &str) -> &[usize] {
        self.children
            .get(uuid)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

/// Parsed files keyed by path. Branch parents are shared by every child, so
/// they are kept; ordinary session files are parsed and dropped one at a time.
#[derive(Default)]
struct FileCache {
    files: HashMap<PathBuf, Rc<ParsedFile>>,
}

impl FileCache {
    fn session(&mut self, path: &Path) -> Result<Rc<ParsedFile>> {
        match self.files.get(path) {
            Some(file) => Ok(file.clone()),
            None => parse_file(path).map(Rc::new),
        }
    }

    fn parent(&mut self, path: &Path) -> Result<Rc<ParsedFile>> {
        if let Some(file) = self.files.get(path) {
            return Ok(file.clone());
        }
        let file = Rc::new(parse_file(path)?);
        self.files.insert(path.to_path_buf(), file.clone());
        Ok(file)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct NodeRef {
    file: usize,
    index: usize,
}

#[derive(Debug)]
struct Chain {
    /// The session's own file first, then each branch parent it continues into.
    files: Vec<Rc<ParsedFile>>,
    /// Active path, root first. Each uuid appears once.
    path: Vec<NodeRef>,
    /// Path position for each uuid on the active path.
    position: HashMap<String, usize>,
    /// Per file, every record the walk passed through, including copies that
    /// were dropped because another file already supplied that uuid.
    walked: Vec<Vec<usize>>,
    corrupt_links: usize,
}

impl Chain {
    fn record(&self, node: NodeRef) -> &Record {
        &self.files[node.file].records[node.index]
    }

    fn path_records(&self) -> Vec<&Record> {
        self.path.iter().map(|node| self.record(*node)).collect()
    }
}

#[derive(Debug, Default)]
struct Branches {
    /// Off-path sibling subtrees outside the session's own file that full
    /// mode shows (own-file records are always shown).
    side: HashSet<NodeRef>,
    rewound: HashSet<NodeRef>,
    /// Path position of each fork point -> the rewound branches leaving it.
    forks: BTreeMap<usize, Vec<RewoundBranch>>,
    rewound_prompts: usize,
}

#[derive(Clone, Debug)]
struct RewoundBranch {
    prompts: Vec<String>,
}

pub fn scan(source: &ClaudeSource) -> Result<ScanResult> {
    let root = source.projects_dir();
    let mut sessions = Vec::new();
    let mut warnings = Vec::new();

    if root.exists() {
        let mut cache = FileCache::default();
        // Sessions sit directly in each project directory. Stopping at depth 2
        // keeps per-session subagents/ and tool-results/ directories out.
        for entry in WalkDir::new(&root)
            .min_depth(2)
            .max_depth(2)
            .follow_links(false)
            .sort_by_file_name()
        {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    warnings.push(format!("Claude Code session scan: {error}"));
                    continue;
                }
            };
            if !entry.file_type().is_file()
                || entry
                    .path()
                    .extension()
                    .and_then(|extension| extension.to_str())
                    != Some("jsonl")
            {
                continue;
            }
            match read_summary(entry.path(), &mut cache) {
                Ok(summary) => sessions.push(summary),
                Err(error) => warnings.push(format!("{}: {error:#}", entry.path().display())),
            }
        }
    } else {
        warnings.push(format!(
            "Claude Code projects directory does not exist: {}",
            root.display()
        ));
    }

    Ok(ScanResult {
        workspaces: store::group_sessions(sessions),
        warnings,
    })
}

fn read_summary(path: &Path, cache: &mut FileCache) -> Result<SessionSummary> {
    let metadata = std::fs::metadata(path).context("read Claude Code session metadata")?;
    let file = cache.session(path)?;
    let chain = resolve_chain(file.clone(), cache);
    let records = chain.path_records();
    let (turns, _, _) = build_clean_conversation(&records, &BTreeMap::new());
    let prompts = turns
        .iter()
        .flat_map(|turn| &turn.prompts)
        .map(|prompt| IndexedPrompt {
            timestamp_secs: prompt
                .timestamp
                .as_deref()
                .and_then(parse_timestamp_ms)
                .map(|timestamp| timestamp.div_euclid(1_000)),
            text: prompt.text.clone(),
        })
        .collect();

    let created_at_ms = file
        .own_timestamp
        .as_deref()
        .or(file.first_timestamp.as_deref())
        .and_then(parse_timestamp_ms)
        .or_else(|| {
            metadata
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|duration| duration.as_millis() as i64)
        })
        .unwrap_or_default();

    Ok(SessionSummary {
        id: file.session_id.clone(),
        path: path.to_path_buf(),
        workspace: file
            .cwd
            .clone()
            .unwrap_or_else(|| "(unknown workspace)".to_owned()),
        created_at_ms,
        backend: CLAUDE_BACKEND.id.to_owned(),
        backend_label: CLAUDE_BACKEND.label.to_owned(),
        name: file.custom_title.clone().or_else(|| file.ai_title.clone()),
        source: if file.forked_from.is_some() {
            "branch".to_owned()
        } else {
            file.entrypoint
                .clone()
                .unwrap_or_else(|| "claude".to_owned())
        },
        cli_version: file.version.clone(),
        schema_version: None,
        agent_path: None,
        archived: false,
        size_bytes: metadata.len(),
        prompts,
    })
}

pub fn load_transcript(session: &SessionSummary) -> Result<Transcript> {
    let mut cache = FileCache::default();
    let file = cache.session(&session.path)?;
    let chain = resolve_chain(file, &mut cache);
    let branches = find_branches(&chain);

    let mut events = Vec::new();
    let tool_names = tool_names(&chain);
    let messages = message_infos(&chain);
    for node in full_order(&chain, &branches) {
        append_full_events(
            &chain,
            node,
            branches.rewound.contains(&node),
            &messages,
            &tool_names,
            &mut events,
        );
    }

    let records = chain.path_records();
    let (turns, clean_events, aborted_turns) = build_clean_conversation(&records, &branches.forks);
    let compacted_windows = records
        .iter()
        .filter(|record| system_subtype(&record.value) == Some("compact_boundary"))
        .count();

    Ok(Transcript {
        session: session.clone(),
        events,
        clean_events,
        turns,
        diagnostics: TranscriptDiagnostics {
            aborted_turns,
            rolled_back_turns: branches.rewound_prompts,
            compacted_windows,
            corrupt_ancestry: chain.corrupt_links
                + chain
                    .files
                    .iter()
                    .map(|file| file.duplicate_uuids)
                    .sum::<usize>(),
            ..TranscriptDiagnostics::default()
        },
        malformed_lines: chain.files.iter().map(|file| file.malformed_lines).sum(),
    })
}

fn parse_file(path: &Path) -> Result<ParsedFile> {
    let file =
        File::open(path).with_context(|| format!("open Claude Code session {}", path.display()))?;
    let session_id = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .context("Claude Code session file has no name")?
        .to_owned();

    let mut parsed = ParsedFile {
        path: path.to_path_buf(),
        session_id,
        records: Vec::new(),
        by_uuid: HashMap::new(),
        children: HashMap::new(),
        forked_from: None,
        cwd: None,
        version: None,
        entrypoint: None,
        custom_title: None,
        ai_title: None,
        own_timestamp: None,
        first_timestamp: None,
        malformed_lines: 0,
        duplicate_uuids: 0,
    };

    for line in BufReader::new(file).lines() {
        let Ok(line) = line else {
            parsed.malformed_lines += 1;
            continue;
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            parsed.malformed_lines += 1;
            continue;
        };
        if !value.is_object() {
            parsed.malformed_lines += 1;
            continue;
        }

        if parsed.cwd.is_none() {
            parsed.cwd = nonblank_field(&value, "cwd");
        }
        if parsed.version.is_none() {
            parsed.version = nonblank_field(&value, "version");
        }
        if parsed.entrypoint.is_none() {
            parsed.entrypoint = nonblank_field(&value, "entrypoint");
        }
        match record_type(&value) {
            "custom-title" => {
                if let Some(title) = nonblank_field(&value, "customTitle") {
                    parsed.custom_title = Some(title);
                }
            }
            "ai-title" => {
                if let Some(title) = nonblank_field(&value, "aiTitle") {
                    parsed.ai_title = Some(title);
                }
            }
            _ => {}
        }
        let copied_from = forked_from(&value);
        if parsed.forked_from.is_none() {
            parsed.forked_from = copied_from.map(str::to_owned);
        }
        let timestamp = nonblank_field(&value, "timestamp");
        if parsed.first_timestamp.is_none() {
            parsed.first_timestamp = timestamp.clone();
        }
        if parsed.own_timestamp.is_none() && copied_from.is_none() {
            parsed.own_timestamp = timestamp.clone();
        }

        // Subagent sidechains have their own transcripts and never belong to
        // the main conversation tree.
        if value.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(uuid) = nonblank_field(&value, "uuid") else {
            continue;
        };
        let parent = match value.get("parentUuid") {
            Some(Value::String(parent)) if !parent.is_empty() => Some(parent.clone()),
            None | Some(Value::Null) => nonblank_field(&value, "logicalParentUuid"),
            _ => {
                parsed.malformed_lines += 1;
                continue;
            }
        };
        if parsed.by_uuid.contains_key(&uuid) {
            parsed.duplicate_uuids += 1;
            continue;
        }
        let index = parsed.records.len();
        parsed.by_uuid.insert(uuid.clone(), index);
        if let Some(parent) = &parent {
            parsed
                .children
                .entry(parent.clone())
                .or_default()
                .push(index);
        }
        parsed.records.push(Record {
            uuid,
            parent,
            timestamp,
            value,
        });
    }
    Ok(parsed)
}

/// Walks parent links from the last uuid record to the root. A branched
/// session's file starts with copies of its parent's records. The path leaves
/// that file when a link names a uuid the file lacks, or loops back to a
/// record already walked there: a branch copies the compaction's preserved
/// tail after the summary, so the boundary's logicalParentUuid points forward
/// to a copy. Either way the walk continues at that uuid in the parent
/// session's file and drops records it already took from a later file. In a
/// file without a branch parent, a loop is a corrupt cycle.
fn resolve_chain(file: Rc<ParsedFile>, cache: &mut FileCache) -> Chain {
    let mut chain = Chain {
        files: vec![file.clone()],
        path: Vec::new(),
        position: HashMap::new(),
        walked: vec![Vec::new()],
        corrupt_links: 0,
    };
    let mut visited_files = HashSet::from([file.path.clone()]);
    let mut current_file = 0;
    let mut seen_in_file = HashSet::new();
    let mut fork_parent: Option<String> = None;
    let mut current = file.records.last().map(|record| record.uuid.clone());

    while let Some(uuid) = current.take() {
        let file = chain.files[current_file].clone();
        if let Some(&index) = file.by_uuid.get(&uuid)
            && seen_in_file.insert(uuid.clone())
        {
            let record = &file.records[index];
            chain.walked[current_file].push(index);
            if !chain.position.contains_key(&uuid) {
                chain.position.insert(uuid, chain.path.len());
                chain.path.push(NodeRef {
                    file: current_file,
                    index,
                });
            }
            if let Some(parent) = forked_from(&record.value) {
                fork_parent = Some(parent.to_owned());
            }
            current = record.parent.clone();
            continue;
        }

        // The root-most walked copy names the session it came from.
        let parent_session = fork_parent.take().or_else(|| file.forked_from.clone());
        let parent_path =
            parent_session.map(|session| file.path.with_file_name(format!("{session}.jsonl")));
        let Some(parent_path) = parent_path.filter(|path| visited_files.insert(path.clone()))
        else {
            chain.corrupt_links += 1;
            break;
        };
        let Ok(parent) = cache.parent(&parent_path) else {
            chain.corrupt_links += 1;
            break;
        };
        chain.files.push(parent);
        chain.walked.push(Vec::new());
        current_file += 1;
        seen_in_file.clear();
        current = Some(uuid);
    }

    // Positions were assigned leaf first.
    let last = chain.path.len().saturating_sub(1);
    for position in chain.position.values_mut() {
        *position = last - *position;
    }
    chain.path.reverse();
    chain
}

/// Collects sibling subtrees hanging off the active path. Siblings come only
/// from the file in which the walk passed the fork point, so a parent
/// session's own continuation after the branch point is never attached.
fn find_branches(chain: &Chain) -> Branches {
    let mut claimed: HashSet<&str> = chain.position.keys().map(String::as_str).collect();
    let mut branches = Branches::default();

    for (file_index, walked) in chain.walked.iter().enumerate() {
        let file = &chain.files[file_index];
        for &index in walked {
            let uuid = file.records[index].uuid.as_str();
            let Some(&anchor) = chain.position.get(uuid) else {
                continue;
            };
            for &child in file.children_of(uuid) {
                if claimed.contains(file.records[child].uuid.as_str()) {
                    continue;
                }
                let subtree = collect_subtree(file, child, &mut claimed);
                // Parallel tool calls branch too; only a prompt the user typed
                // makes a subtree a rewound conversation.
                let prompts = subtree
                    .iter()
                    .filter_map(|&index| typed_prompt(file, index))
                    .collect::<Vec<_>>();
                let nodes = subtree.iter().map(|&index| NodeRef {
                    file: file_index,
                    index,
                });
                if file_index > 0 {
                    branches.side.extend(nodes.clone());
                }
                if !prompts.is_empty() {
                    branches.rewound.extend(nodes);
                    branches.rewound_prompts += prompts.len();
                    branches
                        .forks
                        .entry(anchor)
                        .or_default()
                        .push(RewoundBranch { prompts });
                }
            }
        }
        if file_index == 0 {
            // Everything in the session's own file is shown; parent copies of
            // those records are duplicates.
            claimed.extend(file.records.iter().map(|record| record.uuid.as_str()));
        }
    }
    branches
}

fn collect_subtree<'a>(
    file: &'a ParsedFile,
    root: usize,
    claimed: &mut HashSet<&'a str>,
) -> Vec<usize> {
    claimed.insert(file.records[root].uuid.as_str());
    let mut stack = vec![root];
    let mut subtree = Vec::new();
    while let Some(index) = stack.pop() {
        subtree.push(index);
        for &child in file.children_of(&file.records[index].uuid) {
            if claimed.insert(file.records[child].uuid.as_str()) {
                stack.push(child);
            }
        }
    }
    subtree.sort_unstable();
    subtree
}

fn typed_prompt(file: &ParsedFile, index: usize) -> Option<String> {
    let record = &file.records[index];
    if record_type(&record.value) != "user" {
        return None;
    }
    match user_kind(&record.value) {
        UserKind::Prompt => Some(prompt_text(content(&record.value))),
        UserKind::Command => {
            let local = file.children_of(&record.uuid).iter().any(|&child| {
                record_type(&file.records[child].value) == "user"
                    && user_kind(&file.records[child].value) == UserKind::LocalOutput
            });
            (!local).then(|| describe_command(&joined_text(content(&record.value))))
        }
        _ => None,
    }
}

/// Branch-parent records first (oldest file first), then every record of the
/// session's own file, each in file order.
fn full_order(chain: &Chain, branches: &Branches) -> Vec<NodeRef> {
    let mut order = Vec::new();
    for file_index in (1..chain.files.len()).rev() {
        let mut indices = chain
            .path
            .iter()
            .chain(branches.side.iter())
            .filter(|node| node.file == file_index)
            .map(|node| node.index)
            .collect::<Vec<_>>();
        indices.sort_unstable();
        indices.dedup();
        order.extend(indices.into_iter().map(|index| NodeRef {
            file: file_index,
            index,
        }));
    }
    order.extend((0..chain.files[0].records.len()).map(|index| NodeRef { file: 0, index }));
    order
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UserKind {
    Prompt,
    Command,
    LocalOutput,
    TaskNotification,
    Interrupt,
    ToolResult,
    Meta,
    CompactSummary,
}

fn user_kind(value: &Value) -> UserKind {
    let content = content(value);
    let texts = text_blocks(content);
    if texts
        .iter()
        .any(|text| text.trim_start().starts_with(INTERRUPT_MARKER))
    {
        return UserKind::Interrupt;
    }
    if blocks(content)
        .iter()
        .any(|block| block_type(block) == Some("tool_result"))
    {
        return UserKind::ToolResult;
    }
    if flag(value, "isCompactSummary") {
        return UserKind::CompactSummary;
    }
    if flag(value, "isMeta") {
        return UserKind::Meta;
    }
    let first = texts.first().map(|text| text.trim_start()).unwrap_or("");
    if first.starts_with("<task-notification>") {
        UserKind::TaskNotification
    } else if first.starts_with("<local-command-stdout>")
        || first.starts_with("<local-command-stderr>")
    {
        UserKind::LocalOutput
    } else if first.starts_with("<command-") && first.contains("<command-name>") {
        UserKind::Command
    } else {
        UserKind::Prompt
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AssistantStop {
    Completed,
    ToolUse,
    Truncated,
    Failed,
    Refused,
    LegacyAbsent,
    Other,
}

fn assistant_stop(stop_reason: Option<&str>, api_error: bool) -> AssistantStop {
    if api_error {
        return AssistantStop::Failed;
    }
    match stop_reason {
        Some("end_turn" | "stop_sequence") => AssistantStop::Completed,
        Some("tool_use") => AssistantStop::ToolUse,
        Some("max_tokens") => AssistantStop::Truncated,
        Some("refusal") => AssistantStop::Refused,
        None => AssistantStop::LegacyAbsent,
        Some(_) => AssistantStop::Other,
    }
}

/// What one assistant message (all rows sharing message.id) amounts to.
#[derive(Clone, Debug, Default)]
struct MessageInfo {
    has_tools: bool,
    stop_reason: Option<String>,
    api_error: bool,
    last: Option<NodeRef>,
}

impl MessageInfo {
    fn add(&mut self, value: &Value, node: Option<NodeRef>) {
        self.has_tools |= blocks(content(value))
            .iter()
            .any(|block| block_type(block) == Some("tool_use"));
        if let Some(stop_reason) = message(value).get("stop_reason").and_then(Value::as_str) {
            self.stop_reason = Some(stop_reason.to_owned());
        }
        self.api_error |= flag(value, "isApiErrorMessage");
        if node.is_some() {
            self.last = node;
        }
    }

    fn stop(&self) -> AssistantStop {
        assistant_stop(self.stop_reason.as_deref(), self.api_error)
    }

    /// end_turn/stop_sequence complete a reply; legacy messages without a
    /// stop_reason complete when they make no tool call.
    fn completes(&self) -> bool {
        !self.has_tools
            && matches!(
                self.stop(),
                AssistantStop::Completed | AssistantStop::LegacyAbsent
            )
    }
}

fn message_id(value: &Value) -> Option<&str> {
    message(value)
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

fn message_infos(chain: &Chain) -> HashMap<(usize, String), MessageInfo> {
    let mut infos: HashMap<(usize, String), MessageInfo> = HashMap::new();
    for (file_index, file) in chain.files.iter().enumerate() {
        for (index, record) in file.records.iter().enumerate() {
            if record_type(&record.value) != "assistant" {
                continue;
            }
            if let Some(id) = message_id(&record.value) {
                infos.entry((file_index, id.to_owned())).or_default().add(
                    &record.value,
                    Some(NodeRef {
                        file: file_index,
                        index,
                    }),
                );
            }
        }
    }
    infos
}

fn tool_names(chain: &Chain) -> HashMap<String, String> {
    let mut names = HashMap::new();
    for file in &chain.files {
        for record in &file.records {
            for block in blocks(content(&record.value)) {
                if block_type(block) == Some("tool_use")
                    && let (Some(id), Some(name)) = (
                        block.get("id").and_then(Value::as_str),
                        block.get("name").and_then(Value::as_str),
                    )
                {
                    names.insert(id.to_owned(), name.to_owned());
                }
            }
        }
    }
    names
}

fn append_full_events(
    chain: &Chain,
    node: NodeRef,
    rewound: bool,
    messages: &HashMap<(usize, String), MessageInfo>,
    tool_names: &HashMap<String, String>,
    events: &mut Vec<TranscriptEvent>,
) {
    let record = chain.record(node);
    let value = &record.value;
    let mut push = |kind, title: Option<String>, text: String| {
        events.push(TranscriptEvent {
            sequence: events.len(),
            timestamp: record.timestamp.clone(),
            turn_id: Some(record.uuid.clone()),
            kind,
            title: if rewound { rewound_title(title) } else { title },
            text,
            clean_text: None,
        });
    };

    match record_type(value) {
        "user" => {
            let content = content(value);
            for block in blocks(content) {
                if block_type(block) == Some("tool_result") {
                    let name = block
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .and_then(|id| tool_names.get(id))
                        .map(String::as_str)
                        .unwrap_or("tool");
                    let error = if flag(block, "is_error") {
                        " · error"
                    } else {
                        ""
                    };
                    push(
                        EventKind::ToolResult,
                        Some(format!("{name}{error}")),
                        block.get("content").map(content_text).unwrap_or_default(),
                    );
                }
            }
            let text = joined_text(content);
            match user_kind(value) {
                UserKind::Prompt => push(EventKind::User, None, prompt_text(content)),
                UserKind::Command => push(
                    EventKind::User,
                    Some("Slash command".to_owned()),
                    describe_command(&text),
                ),
                UserKind::LocalOutput => push(
                    EventKind::System,
                    Some("Command output".to_owned()),
                    local_output(&text),
                ),
                UserKind::TaskNotification => push(
                    EventKind::Custom,
                    Some("Task notification".to_owned()),
                    text,
                ),
                UserKind::Interrupt => {
                    push(EventKind::System, Some("Interrupted".to_owned()), text)
                }
                UserKind::Meta => push(
                    EventKind::Custom,
                    Some("Meta message".to_owned()),
                    prompt_text(content),
                ),
                UserKind::CompactSummary => push(
                    EventKind::System,
                    Some("Compaction summary".to_owned()),
                    text,
                ),
                UserKind::ToolResult => {}
            }
        }
        "assistant" => {
            let info = match message_id(value) {
                Some(id) => messages
                    .get(&(node.file, id.to_owned()))
                    .cloned()
                    .unwrap_or_default(),
                None => {
                    let mut info = MessageInfo::default();
                    info.add(value, Some(node));
                    info
                }
            };
            let title = assistant_title(value);
            if info.api_error {
                push(
                    EventKind::System,
                    Some("API error".to_owned()),
                    joined_text(content(value)),
                );
                return;
            }
            let text_kind = if info.completes() {
                EventKind::Answer
            } else {
                EventKind::Commentary
            };
            for block in blocks(content(value)) {
                match block_type(block) {
                    Some("text") => push(
                        text_kind,
                        title.clone(),
                        block
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    ),
                    Some("tool_use") => push(
                        EventKind::ToolCall,
                        block.get("name").and_then(Value::as_str).map(str::to_owned),
                        block.get("input").map(pretty_value).unwrap_or_default(),
                    ),
                    // Thinking is intentionally never shown.
                    _ => {}
                }
            }
            if let Some(text) = content(value).as_str() {
                push(text_kind, title.clone(), text.to_owned());
            }
            if info.last == Some(node) {
                match info.stop() {
                    AssistantStop::Truncated => push(
                        EventKind::System,
                        Some("Assistant output truncated".to_owned()),
                        "Claude Code stopped at the output token limit.".to_owned(),
                    ),
                    AssistantStop::Refused => push(
                        EventKind::System,
                        Some("Assistant refused".to_owned()),
                        "Claude Code recorded a refusal stop.".to_owned(),
                    ),
                    _ => {}
                }
            }
        }
        "system" => {
            let subtype = system_subtype(value).unwrap_or("system");
            let text = value
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match subtype {
                "compact_boundary" => push(
                    EventKind::System,
                    Some("Context compacted".to_owned()),
                    compaction_text(value, text),
                ),
                "local_command" => push(
                    EventKind::System,
                    Some("Local command".to_owned()),
                    local_command_text(text),
                ),
                _ if text.trim().is_empty() => {}
                "informational" => push(EventKind::System, Some("Notice".to_owned()), text.into()),
                "away_summary" => push(
                    EventKind::System,
                    Some("Away summary".to_owned()),
                    text.into(),
                ),
                "api_error" => push(EventKind::System, Some("API error".to_owned()), text.into()),
                other => push(
                    EventKind::System,
                    Some(format!("System · {other}")),
                    text.into(),
                ),
            }
        }
        "attachment" => {
            let attachment = value.get("attachment").unwrap_or(&Value::Null);
            if attachment.get("type").and_then(Value::as_str) == Some("queued_command") {
                push(
                    EventKind::User,
                    Some("Queued prompt".to_owned()),
                    attachment
                        .get("prompt")
                        .map(content_text)
                        .unwrap_or_default(),
                );
            }
        }
        _ => {}
    }
}

fn rewound_title(title: Option<String>) -> Option<String> {
    Some(match title {
        Some(title) => format!("Rewound branch · {title}"),
        None => "Rewound branch".to_owned(),
    })
}

fn compaction_text(value: &Value, text: &str) -> String {
    let mut output = if text.trim().is_empty() {
        "Claude Code compacted earlier context.".to_owned()
    } else {
        text.to_owned()
    };
    let metadata = value.get("compactMetadata");
    let trigger = metadata
        .and_then(|metadata| metadata.get("trigger"))
        .and_then(Value::as_str);
    let tokens = metadata
        .and_then(|metadata| metadata.get("preTokens"))
        .and_then(Value::as_u64);
    match (trigger, tokens) {
        (Some(trigger), Some(tokens)) => {
            output.push_str(&format!(" ({trigger}, {tokens} tokens before)"))
        }
        (Some(trigger), None) => output.push_str(&format!(" ({trigger})")),
        (None, Some(tokens)) => output.push_str(&format!(" ({tokens} tokens before)")),
        (None, None) => {}
    }
    output
}

fn local_command_text(text: &str) -> String {
    let command = describe_command(text);
    match tag_content(text, "local-command-stdout").map(str::trim) {
        Some(output) if !output.is_empty() && command != text.trim() => {
            format!("{command}\n\n{output}")
        }
        _ => command,
    }
}

#[derive(Clone, Debug)]
struct CleanReply {
    id: String,
    event: TranscriptEvent,
}

#[derive(Debug)]
struct AssistantAttempt {
    id: String,
    sequence: usize,
    timestamp: Option<String>,
    event: Option<TranscriptEvent>,
    stop: AssistantStop,
    has_tools: bool,
    error_detail: Option<String>,
}

/// Rows of the assistant message currently being read.
#[derive(Debug)]
struct OpenMessage {
    message_id: Option<String>,
    record_id: String,
    sequence: usize,
    timestamp: Option<String>,
    title: Option<String>,
    texts: Vec<String>,
    info: MessageInfo,
}

#[derive(Debug)]
struct PendingTurn {
    id: String,
    sequence: usize,
    prompt: TranscriptEvent,
    open: Option<OpenMessage>,
    last_assistant: Option<AssistantAttempt>,
    completed: Option<CleanReply>,
    last_text: Option<CleanReply>,
    text_replies: usize,
    /// Position and timestamp of an interrupt marker not followed by a new
    /// assistant message.
    interrupted: Option<(usize, Option<String>)>,
}

impl PendingTurn {
    fn new(sequence: usize, record: &Record, text: String) -> Self {
        Self {
            id: record.uuid.clone(),
            sequence,
            prompt: TranscriptEvent {
                sequence,
                timestamp: record.timestamp.clone(),
                turn_id: Some(record.uuid.clone()),
                kind: EventKind::User,
                title: None,
                text,
                clean_text: None,
            },
            open: None,
            last_assistant: None,
            completed: None,
            last_text: None,
            text_replies: 0,
            interrupted: None,
        }
    }

    fn add_assistant_row(&mut self, sequence: usize, record: &Record) {
        let id = message_id(&record.value);
        let continues = id.is_some()
            && self
                .open
                .as_ref()
                .is_some_and(|open| open.message_id.as_deref() == id);
        if !continues {
            self.close_message();
            self.interrupted = None;
            self.open = Some(OpenMessage {
                message_id: id.map(str::to_owned),
                record_id: record.uuid.clone(),
                sequence,
                timestamp: record.timestamp.clone(),
                title: assistant_title(&record.value),
                texts: Vec::new(),
                info: MessageInfo::default(),
            });
        }
        let open = self.open.as_mut().expect("open assistant message");
        open.info.add(&record.value, None);
        open.timestamp = record.timestamp.clone().or(open.timestamp.take());
        open.texts.extend(
            text_blocks(content(&record.value))
                .into_iter()
                .filter(|text| !text.trim().is_empty())
                .map(str::to_owned),
        );
    }

    fn interrupt(&mut self, sequence: usize, record: &Record) {
        self.close_message();
        self.interrupted = Some((sequence, record.timestamp.clone()));
    }

    fn close_message(&mut self) {
        let Some(open) = self.open.take() else {
            return;
        };
        let text = open.texts.join("\n\n");
        let stop = open.info.stop();
        let event = |kind| TranscriptEvent {
            sequence: open.sequence,
            timestamp: open.timestamp.clone(),
            turn_id: Some(self.id.clone()),
            kind,
            title: open.title.clone(),
            text: text.clone(),
            clean_text: None,
        };
        let reply = (!text.is_empty() && !open.info.api_error).then(|| CleanReply {
            id: open.record_id.clone(),
            event: event(EventKind::Commentary),
        });
        if let Some(reply) = &reply {
            self.last_text = Some(reply.clone());
            self.text_replies += 1;
            if open.info.completes() {
                self.completed = Some(CleanReply {
                    id: open.record_id.clone(),
                    event: event(EventKind::Answer),
                });
            }
        }
        self.last_assistant = Some(AssistantAttempt {
            id: open.record_id.clone(),
            sequence: open.sequence,
            timestamp: open.timestamp.clone(),
            event: reply.map(|reply| reply.event),
            stop,
            has_tools: open.info.has_tools,
            error_detail: open.info.api_error.then(|| text.clone()),
        });
    }

    /// Where the status line belongs: the latest attempt, or the prompt.
    fn status_anchor(&self) -> (usize, Option<String>) {
        if let Some((sequence, timestamp)) = &self.interrupted {
            return (*sequence, timestamp.clone());
        }
        self.last_assistant
            .as_ref()
            .map(|last| (last.sequence, last.timestamp.clone()))
            .unwrap_or_else(|| (self.prompt.sequence, self.prompt.timestamp.clone()))
    }

    fn finish(self) -> ConversationTurn {
        let mut result = ConversationTurn {
            turn_id: Some(self.id),
            sequence: self.sequence,
            prompts: vec![self.prompt],
            final_answers: Vec::new(),
            partial_output: None,
            outcome: TurnOutcome::Waiting,
            status: Some("No assistant reply recorded.".to_owned()),
            reply_kind: ReplyKind::None,
            reply_id: None,
            hidden_replies: 0,
        };
        let interrupted = self.interrupted.is_some();
        let Some(last) = self.last_assistant else {
            if interrupted {
                result.outcome = TurnOutcome::Aborted;
                result.status = Some("Interrupted before any reply.".to_owned());
            }
            return result;
        };

        let (outcome, status) = if interrupted {
            (TurnOutcome::Aborted, "Interrupted by the user.".to_owned())
        } else {
            match last.stop {
                AssistantStop::Failed => (
                    TurnOutcome::Error,
                    match last.error_detail.as_deref().map(str::trim) {
                        Some(detail) if !detail.is_empty() => {
                            format!("Latest response failed: {detail}")
                        }
                        _ => "Latest response failed.".to_owned(),
                    },
                ),
                AssistantStop::Refused => (
                    TurnOutcome::Error,
                    "Latest response was refused.".to_owned(),
                ),
                AssistantStop::Truncated => (
                    TurnOutcome::Truncated,
                    "Latest response hit the output token limit.".to_owned(),
                ),
                _ => (
                    TurnOutcome::Incomplete,
                    "No completed reply at this point.".to_owned(),
                ),
            }
        };
        result.outcome = outcome;
        result.status = Some(status);

        let failed = interrupted
            || matches!(
                last.stop,
                AssistantStop::Failed | AssistantStop::Refused | AssistantStop::Truncated
            );
        let selected = if failed {
            if let Some(event) = last.event {
                result.reply_kind = ReplyKind::Partial;
                Some(CleanReply { id: last.id, event })
            } else {
                let selected = self.completed.or(self.last_text);
                if selected.is_some() {
                    result.reply_kind = ReplyKind::Previous;
                }
                selected
            }
        } else if !last.has_tools
            && self
                .completed
                .as_ref()
                .is_some_and(|completed| completed.id == last.id)
        {
            result.outcome = TurnOutcome::Completed;
            result.status = None;
            result.reply_kind = ReplyKind::Completed;
            self.completed
        } else {
            let has_completed = self.completed.is_some();
            let selected = self.completed.or(self.last_text);
            if selected.is_some() {
                result.reply_kind = if has_completed {
                    ReplyKind::Previous
                } else {
                    ReplyKind::Partial
                };
            }
            selected
        };

        if let Some(mut selected) = selected {
            result.reply_id = Some(selected.id.clone());
            match result.reply_kind {
                ReplyKind::Completed => result.final_answers.push(selected.event),
                ReplyKind::Partial => {
                    selected.event.kind = EventKind::Commentary;
                    selected.event.title =
                        reply_title("Partial assistant reply", selected.event.title);
                    result.partial_output = Some(selected.event);
                }
                ReplyKind::Previous => {
                    // An earlier completion must not look like the latest
                    // attempt succeeded.
                    selected.event.kind = EventKind::Commentary;
                    selected.event.title =
                        reply_title("Earlier assistant reply", selected.event.title);
                    result.partial_output = Some(selected.event);
                }
                ReplyKind::None => {}
            }
        }
        result.hidden_replies = self
            .text_replies
            .saturating_sub(usize::from(result.reply_kind != ReplyKind::None));
        result
    }
}

/// Groups the active path into chronological turns. Each prompt or kept
/// slash command opens a turn; tool results, notifications, meta records and
/// system records never do. `forks` adds one summary event per fork point.
fn build_clean_conversation(
    path: &[&Record],
    forks: &BTreeMap<usize, Vec<RewoundBranch>>,
) -> (Vec<ConversationTurn>, Vec<TranscriptEvent>, usize) {
    let mut turns = Vec::new();
    let mut events = Vec::new();
    let mut current: Option<PendingTurn> = None;
    let mut pending_forks: Vec<TranscriptEvent> = Vec::new();

    for (position, record) in path.iter().enumerate() {
        match record_type(&record.value) {
            "user" => match user_kind(&record.value) {
                UserKind::Prompt => {
                    let text = prompt_text(content(&record.value));
                    start_turn(
                        &mut current,
                        PendingTurn::new(position, record, text),
                        &mut turns,
                        &mut events,
                        &mut pending_forks,
                    );
                }
                UserKind::Command => {
                    // A command answered locally is not a conversation turn.
                    let local = path.get(position + 1).is_some_and(|next| {
                        record_type(&next.value) == "user"
                            && user_kind(&next.value) == UserKind::LocalOutput
                    });
                    if !local {
                        let text = describe_command(&joined_text(content(&record.value)));
                        start_turn(
                            &mut current,
                            PendingTurn::new(position, record, text),
                            &mut turns,
                            &mut events,
                            &mut pending_forks,
                        );
                    }
                }
                UserKind::Interrupt => {
                    if let Some(turn) = current.as_mut() {
                        turn.interrupt(position, record);
                    }
                }
                _ => {}
            },
            "assistant" => {
                if let Some(turn) = current.as_mut() {
                    turn.add_assistant_row(position, record);
                }
            }
            _ => {}
        }
        if let Some(branches) = forks.get(&position) {
            pending_forks.push(fork_event(position, record, branches));
        }
    }
    if let Some(turn) = current {
        append_clean_turn(turn, &mut turns, &mut events);
    }
    events.append(&mut pending_forks);
    let aborted = turns
        .iter()
        .filter(|turn| turn.outcome == TurnOutcome::Aborted)
        .count();
    (turns, events, aborted)
}

fn start_turn(
    current: &mut Option<PendingTurn>,
    next: PendingTurn,
    turns: &mut Vec<ConversationTurn>,
    events: &mut Vec<TranscriptEvent>,
    pending_forks: &mut Vec<TranscriptEvent>,
) {
    if let Some(turn) = current.take() {
        append_clean_turn(turn, turns, events);
    }
    events.append(pending_forks);
    *current = Some(next);
}

fn append_clean_turn(
    mut pending: PendingTurn,
    turns: &mut Vec<ConversationTurn>,
    events: &mut Vec<TranscriptEvent>,
) {
    pending.close_message();
    let (sequence, timestamp) = pending.status_anchor();
    let turn = pending.finish();
    events.extend(turn.prompts.iter().cloned());
    events.extend(turn.final_answers.iter().cloned());
    if let Some(partial) = &turn.partial_output {
        events.push(partial.clone());
    }
    if let Some(status) = &turn.status {
        events.push(TranscriptEvent {
            sequence,
            timestamp,
            turn_id: turn.turn_id.clone(),
            kind: EventKind::System,
            title: Some(
                match turn.outcome {
                    TurnOutcome::Waiting => "Waiting for assistant",
                    TurnOutcome::Incomplete | TurnOutcome::InProgress => "Turn incomplete",
                    TurnOutcome::Aborted => "Turn interrupted",
                    TurnOutcome::Error => "Turn failed",
                    TurnOutcome::Truncated => "Turn truncated",
                    TurnOutcome::RolledBack => "Turn rolled back",
                    TurnOutcome::Completed => "Completed",
                    TurnOutcome::Unknown => "Turn status unknown",
                }
                .to_owned(),
            ),
            text: status.clone(),
            clean_text: None,
        });
    }
    turns.push(turn);
}

fn fork_event(position: usize, record: &Record, branches: &[RewoundBranch]) -> TranscriptEvent {
    let mut text = if branches.len() == 1 {
        "1 rewound branch leaves the conversation here; full mode shows it.".to_owned()
    } else {
        format!(
            "{} rewound branches leave the conversation here; full mode shows them.",
            branches.len()
        )
    };
    for branch in branches {
        let first = branch
            .prompts
            .first()
            .map(|prompt| one_line(prompt, 80))
            .unwrap_or_default();
        text.push_str(&format!("\n- {first}"));
        let more = branch.prompts.len() - 1;
        if more > 0 {
            text.push_str(&format!(
                " (+{more} more prompt{})",
                if more == 1 { "" } else { "s" }
            ));
        }
    }
    TranscriptEvent {
        sequence: position,
        timestamp: record.timestamp.clone(),
        turn_id: Some(record.uuid.clone()),
        kind: EventKind::System,
        title: Some(if branches.len() == 1 {
            "Rewound branch".to_owned()
        } else {
            "Rewound branches".to_owned()
        }),
        text,
        clean_text: None,
    }
}

fn reply_title(prefix: &str, original: Option<String>) -> Option<String> {
    Some(match original {
        Some(original) => format!("{prefix} · {original}"),
        None => prefix.to_owned(),
    })
}

fn assistant_title(value: &Value) -> Option<String> {
    message(value)
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty() && *model != "<synthetic>")
        .map(str::to_owned)
}

fn record_type(value: &Value) -> &str {
    value.get("type").and_then(Value::as_str).unwrap_or("")
}

fn system_subtype(value: &Value) -> Option<&str> {
    (record_type(value) == "system")
        .then(|| value.get("subtype").and_then(Value::as_str))
        .flatten()
}

fn forked_from(value: &Value) -> Option<&str> {
    value
        .get("forkedFrom")
        .and_then(|fork| fork.get("sessionId"))
        .and_then(Value::as_str)
        .filter(|session| !session.is_empty())
}

fn message(value: &Value) -> &Value {
    value.get("message").unwrap_or(&Value::Null)
}

fn content(value: &Value) -> &Value {
    message(value).get("content").unwrap_or(&Value::Null)
}

fn blocks(content: &Value) -> &[Value] {
    content.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn block_type(block: &Value) -> Option<&str> {
    block.get("type").and_then(Value::as_str)
}

fn text_blocks(content: &Value) -> Vec<&str> {
    match content {
        Value::String(text) => vec![text.as_str()],
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block_type(block) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect(),
        _ => Vec::new(),
    }
}

fn joined_text(content: &Value) -> String {
    text_blocks(content).join("\n\n")
}

fn flag(value: &Value, field: &str) -> bool {
    value.get(field).and_then(Value::as_bool) == Some(true)
}

fn nonblank_field(value: &Value, field: &str) -> Option<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn prompt_text(content: &Value) -> String {
    let text = text_blocks(content)
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let images = blocks(content)
        .iter()
        .filter(|block| block_type(block) == Some("image"))
        .count();
    let attachment = (images > 0).then(|| {
        format!(
            "[{images} image{} attached]",
            if images == 1 { "" } else { "s" }
        )
    });
    let prompt = [(!text.is_empty()).then_some(text), attachment]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n\n");
    if prompt.is_empty() {
        "[Empty user message]".to_owned()
    } else {
        prompt
    }
}

/// Tool results and queued prompts: text, with images as placeholders.
fn content_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| match block_type(block) {
                Some("text") => block.get("text").and_then(Value::as_str).map(str::to_owned),
                Some("image") => Some(image_placeholder(block)),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        Value::Null => String::new(),
        other => pretty_value(other),
    }
}

fn image_placeholder(block: &Value) -> String {
    block
        .get("source")
        .and_then(|source| source.get("media_type"))
        .and_then(Value::as_str)
        .map(|media| format!("[image: {media}]"))
        .unwrap_or_else(|| "[image]".to_owned())
}

fn tag_content<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = start + text[start..].find(&close)?;
    Some(&text[start..end])
}

/// "/name args" from Claude Code's <command-name>/<command-args> markup.
fn describe_command(text: &str) -> String {
    let name = tag_content(text, "command-name")
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let args = tag_content(text, "command-args")
        .map(str::trim)
        .filter(|args| !args.is_empty());
    match (name, args) {
        (Some(name), Some(args)) => format!("{name} {args}"),
        (Some(name), None) => name.to_owned(),
        _ => text.trim().to_owned(),
    }
}

fn local_output(text: &str) -> String {
    tag_content(text, "local-command-stdout")
        .or_else(|| tag_content(text, "local-command-stderr"))
        .map(str::trim)
        .unwrap_or(text)
        .to_owned()
}

fn pretty_value(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

fn parse_timestamp_ms(timestamp: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(|time| time.timestamp_millis())
}

fn one_line(value: &str, max_chars: usize) -> String {
    crate::model::one_line(value, max_chars)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn linear(values: Vec<Value>) -> Vec<Record> {
        values
            .into_iter()
            .enumerate()
            .map(|(index, value)| Record {
                uuid: format!("r{index}"),
                parent: index.checked_sub(1).map(|parent| format!("r{parent}")),
                timestamp: Some(format!("2026-09-10T00:00:{index:02}Z")),
                value,
            })
            .collect()
    }

    fn clean_with_events(values: Vec<Value>) -> (Vec<ConversationTurn>, Vec<TranscriptEvent>) {
        let records = linear(values);
        let path = records.iter().collect::<Vec<_>>();
        let (turns, events, _) = build_clean_conversation(&path, &BTreeMap::new());
        (turns, events)
    }

    fn clean(values: Vec<Value>) -> Vec<ConversationTurn> {
        clean_with_events(values).0
    }

    fn user(content: Value) -> Value {
        json!({"type":"user", "message":{"role":"user", "content":content}})
    }

    fn assistant(id: &str, content: Vec<Value>, stop_reason: Option<&str>) -> Value {
        json!({
            "type":"assistant",
            "message":{
                "id":id, "role":"assistant", "model":"claude-test",
                "content":content, "stop_reason":stop_reason
            }
        })
    }

    fn text(value: &str) -> Value {
        json!({"type":"text", "text":value})
    }

    fn thinking() -> Value {
        json!({"type":"thinking", "thinking":"HIDDEN_THINKING", "signature":"sig"})
    }

    fn tool_use(id: &str) -> Value {
        json!({"type":"tool_use", "id":id, "name":"Read", "input":{"file_path":"x"}})
    }

    fn tool_result(id: &str) -> Value {
        user(json!([{"type":"tool_result", "tool_use_id":id, "content":"TOOL_OUTPUT"}]))
    }

    fn selected_reply(turn: &ConversationTurn) -> Option<&str> {
        turn.final_answers
            .first()
            .or(turn.partial_output.as_ref())
            .map(|event| event.text.as_str())
    }

    #[test]
    fn rows_sharing_a_message_id_form_one_reply_without_thinking() {
        let turns = clean(vec![
            user(json!("Question")),
            assistant("m1", vec![thinking()], Some("end_turn")),
            assistant("m1", vec![text("Part one")], Some("end_turn")),
            assistant("m1", vec![text("Part two")], Some("end_turn")),
        ]);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].outcome, TurnOutcome::Completed);
        assert_eq!(selected_reply(&turns[0]), Some("Part one\n\nPart two"));
        assert_eq!(turns[0].hidden_replies, 0);
        assert!(!format!("{turns:?}").contains("HIDDEN_THINKING"));
    }

    #[test]
    fn tool_use_means_more_work_and_end_turn_or_stop_sequence_completes() {
        let turns = clean(vec![
            user(json!("Question")),
            assistant("m1", vec![text("Checking")], Some("tool_use")),
            assistant("m1", vec![tool_use("t1")], Some("tool_use")),
            tool_result("t1"),
            assistant("m2", vec![text("Done")], Some("end_turn")),
            user(json!("Second")),
            assistant(
                "m3",
                vec![text("Stopped at a sequence")],
                Some("stop_sequence"),
            ),
        ]);
        assert_eq!(selected_reply(&turns[0]), Some("Done"));
        assert_eq!(turns[0].hidden_replies, 1);
        assert_eq!(turns[1].outcome, TurnOutcome::Completed);

        let unfinished = clean(vec![
            user(json!("Question")),
            assistant(
                "m1",
                vec![text("Checking"), tool_use("t1")],
                Some("tool_use"),
            ),
            tool_result("t1"),
        ]);
        assert_eq!(unfinished[0].outcome, TurnOutcome::Incomplete);
        assert_eq!(unfinished[0].reply_kind, ReplyKind::Partial);
    }

    #[test]
    fn truncation_api_errors_and_refusals_are_not_success() {
        let truncated = clean(vec![
            user(json!("Q")),
            assistant("m1", vec![text("Cut off")], Some("max_tokens")),
        ]);
        assert_eq!(truncated[0].outcome, TurnOutcome::Truncated);
        assert_eq!(truncated[0].reply_kind, ReplyKind::Partial);
        assert_eq!(selected_reply(&truncated[0]), Some("Cut off"));

        let mut api_error = assistant("m2", vec![text("API Error: overloaded")], None);
        api_error["isApiErrorMessage"] = json!(true);
        let failed = clean(vec![
            user(json!("Q")),
            assistant("m1", vec![text("Earlier answer")], Some("end_turn")),
            api_error,
        ]);
        assert_eq!(failed[0].outcome, TurnOutcome::Error);
        assert_eq!(failed[0].reply_kind, ReplyKind::Previous);
        assert_eq!(selected_reply(&failed[0]), Some("Earlier answer"));
        assert_eq!(
            failed[0].status.as_deref(),
            Some("Latest response failed: API Error: overloaded")
        );

        let refused = clean(vec![
            user(json!("Q")),
            assistant("m1", vec![text("No")], Some("refusal")),
        ]);
        assert_eq!(refused[0].outcome, TurnOutcome::Error);
    }

    #[test]
    fn legacy_messages_without_stop_reason_complete_only_without_tools() {
        let mut absent = assistant("m1", vec![text("Legacy answer")], None);
        absent["message"]
            .as_object_mut()
            .unwrap()
            .remove("stop_reason");
        let turns = clean(vec![user(json!("Q")), absent]);
        assert_eq!(turns[0].outcome, TurnOutcome::Completed);

        let null_stop = clean(vec![
            user(json!("Q")),
            assistant("m1", vec![text("Also legacy")], None),
        ]);
        assert_eq!(null_stop[0].outcome, TurnOutcome::Completed);

        let with_tool = clean(vec![
            user(json!("Q")),
            assistant("m1", vec![text("Calling"), tool_use("t1")], None),
        ]);
        assert_eq!(with_tool[0].outcome, TurnOutcome::Incomplete);

        let thinking_only = clean(vec![
            user(json!("Q")),
            assistant("m1", vec![thinking()], None),
        ]);
        assert_eq!(thinking_only[0].outcome, TurnOutcome::Incomplete);
        assert_eq!(thinking_only[0].reply_kind, ReplyKind::None);
    }

    #[test]
    fn interrupt_marker_aborts_the_turn_until_a_new_reply_starts() {
        let (turns, events) = clean_with_events(vec![
            user(json!("Q")),
            assistant("m1", vec![text("Working")], Some("tool_use")),
            assistant("m1", vec![tool_use("t1")], Some("tool_use")),
            tool_result("t1"),
            user(json!([text("[Request interrupted by user for tool use]")])),
        ]);
        assert_eq!(turns[0].outcome, TurnOutcome::Aborted);
        assert_eq!(turns[0].reply_kind, ReplyKind::Partial);
        assert_eq!(selected_reply(&turns[0]), Some("Working"));
        let status = events.last().unwrap();
        assert_eq!(status.title.as_deref(), Some("Turn interrupted"));
        assert_eq!(status.sequence, 4, "status anchors to the interrupt record");

        let before_reply = clean(vec![
            user(json!("Q")),
            user(json!("[Request interrupted by user]")),
        ]);
        assert_eq!(before_reply.len(), 1, "the marker is not a prompt");
        assert_eq!(before_reply[0].outcome, TurnOutcome::Aborted);
        assert_eq!(
            before_reply[0].status.as_deref(),
            Some("Interrupted before any reply.")
        );

        let resumed = clean(vec![
            user(json!("Q")),
            assistant("m1", vec![text("Partial")], Some("tool_use")),
            user(json!("[Request interrupted by user]")),
            assistant("m2", vec![text("Recovered")], Some("end_turn")),
        ]);
        assert_eq!(resumed[0].outcome, TurnOutcome::Completed);
    }

    #[test]
    fn local_commands_notifications_meta_and_summaries_are_not_prompts() {
        let mut meta = user(json!([text("Expanded skill body")]));
        meta["isMeta"] = json!(true);
        let mut summary = user(json!("This session is being continued..."));
        summary["isCompactSummary"] = json!(true);
        let turns = clean(vec![
            user(json!(
                "<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args></command-args>"
            )),
            user(json!(
                "<local-command-stdout>Set model</local-command-stdout>"
            )),
            user(json!(
                "<command-message>review</command-message>\n<command-name>/review</command-name>\n<command-args>src</command-args>"
            )),
            meta,
            assistant("m1", vec![text("First reply")], Some("end_turn")),
            user(json!(
                "<task-notification>\n<task-id>t</task-id>\n</task-notification>"
            )),
            assistant("m2", vec![text("After notification")], Some("end_turn")),
            summary,
        ]);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].prompts[0].text, "/review src");
        assert_eq!(selected_reply(&turns[0]), Some("After notification"));
        assert_eq!(turns[0].hidden_replies, 1);
    }

    #[test]
    fn prompts_replace_image_data_with_a_count() {
        let turns = clean(vec![
            user(json!([
                {"type":"image", "source":{"type":"base64", "media_type":"image/png", "data":"BASE64_SECRET"}},
                text("Look at this"),
            ])),
            user(json!("")),
        ]);
        assert_eq!(
            turns[0].prompts[0].text,
            "Look at this\n\n[1 image attached]"
        );
        assert_eq!(turns[1].prompts[0].text, "[Empty user message]");
        assert!(!format!("{turns:?}").contains("BASE64_SECRET"));
    }

    fn write_session(directory: &Path, name: &str, records: &[Value]) -> PathBuf {
        let path = directory.join(format!("{name}.jsonl"));
        let body = records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, body).unwrap();
        path
    }

    fn node(uuid: &str, parent: Option<&str>, mut value: Value) -> Value {
        value["uuid"] = json!(uuid);
        value["parentUuid"] = json!(parent);
        value
    }

    fn chain_for(path: &Path) -> Chain {
        let mut cache = FileCache::default();
        let file = cache.session(path).unwrap();
        resolve_chain(file, &mut cache)
    }

    fn path_uuids(chain: &Chain) -> Vec<&str> {
        chain
            .path_records()
            .into_iter()
            .map(|record| record.uuid.as_str())
            .collect()
    }

    #[test]
    fn compact_boundary_follows_its_logical_parent() {
        let directory = tempfile::tempdir().unwrap();
        let mut boundary = node(
            "c",
            None,
            json!({"type":"system", "subtype":"compact_boundary", "content":"Conversation compacted"}),
        );
        boundary["logicalParentUuid"] = json!("a");
        let path = write_session(
            directory.path(),
            "s",
            &[
                node("u", None, user(json!("Before"))),
                node(
                    "a",
                    Some("u"),
                    assistant("m1", vec![text("Old")], Some("end_turn")),
                ),
                boundary,
                node("u2", Some("c"), user(json!("After"))),
            ],
        );
        let chain = chain_for(&path);
        assert_eq!(path_uuids(&chain), vec!["u", "a", "c", "u2"]);
        assert_eq!(chain.corrupt_links, 0);
    }

    #[test]
    fn rewound_branches_need_a_typed_prompt_but_parallel_tool_results_do_not_count() {
        let directory = tempfile::tempdir().unwrap();
        let path = write_session(
            directory.path(),
            "s",
            &[
                node("u1", None, user(json!("Read two files"))),
                node(
                    "a1",
                    Some("u1"),
                    assistant("m1", vec![tool_use("ta")], Some("tool_use")),
                ),
                node(
                    "a1b",
                    Some("a1"),
                    assistant("m1", vec![tool_use("tb")], Some("tool_use")),
                ),
                node("ra", Some("a1"), tool_result("ta")),
                node("rb", Some("a1b"), tool_result("tb")),
                node(
                    "a2",
                    Some("rb"),
                    assistant("m2", vec![text("Read both")], Some("end_turn")),
                ),
                node("old", Some("a2"), user(json!("Abandoned idea"))),
                node(
                    "old-a",
                    Some("old"),
                    assistant("m3", vec![text("Abandoned reply")], Some("end_turn")),
                ),
                node("new", Some("a2"), user(json!("Better idea"))),
                node(
                    "new-a",
                    Some("new"),
                    assistant("m4", vec![text("Better reply")], Some("end_turn")),
                ),
            ],
        );
        let chain = chain_for(&path);
        assert_eq!(
            path_uuids(&chain),
            vec!["u1", "a1", "a1b", "rb", "a2", "new", "new-a"]
        );
        let branches = find_branches(&chain);
        let rewound = branches
            .rewound
            .iter()
            .map(|node| chain.record(*node).uuid.as_str())
            .collect::<HashSet<_>>();
        assert_eq!(rewound, HashSet::from(["old", "old-a"]));
        assert_eq!(branches.rewound_prompts, 1);
        let fork = chain.position["a2"];
        assert_eq!(branches.forks.keys().copied().collect::<Vec<_>>(), [fork]);

        let records = chain.path_records();
        let (turns, events, _) = build_clean_conversation(&records, &branches.forks);
        assert_eq!(turns.len(), 2);
        let titles = events
            .iter()
            .map(|event| event.title.as_deref().unwrap_or(event.text.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            titles,
            vec![
                "Read two files",
                "claude-test",
                "Rewound branch",
                "Better idea",
                "claude-test"
            ]
        );
        assert!(events[2].text.contains("- Abandoned idea"));
    }

    #[test]
    fn a_link_cycle_without_a_branch_parent_is_corrupt_and_bounded() {
        let directory = tempfile::tempdir().unwrap();
        let path = write_session(
            directory.path(),
            "s",
            &[
                node("a", Some("b"), user(json!("Cycle one"))),
                node("b", Some("a"), user(json!("Cycle two"))),
            ],
        );
        let chain = chain_for(&path);
        assert_eq!(chain.corrupt_links, 1);
        assert_eq!(path_uuids(&chain), vec!["a", "b"]);

        let missing = write_session(
            directory.path(),
            "m",
            &[node("leaf", Some("gone"), user(json!("Orphan")))],
        );
        let chain = chain_for(&missing);
        assert_eq!(chain.corrupt_links, 1);
        assert_eq!(path_uuids(&chain), vec!["leaf"]);
    }

    #[test]
    fn command_markup_is_described_as_a_slash_command() {
        assert_eq!(
            describe_command(
                "<command-message>review</command-message>\n<command-name>/review</command-name>\n<command-args> src </command-args>"
            ),
            "/review src"
        );
        assert_eq!(
            describe_command("<command-name>/clear</command-name>"),
            "/clear"
        );
        assert_eq!(describe_command("plain"), "plain");
        assert_eq!(
            local_output("<local-command-stdout>ok</local-command-stdout>"),
            "ok"
        );
    }
}
