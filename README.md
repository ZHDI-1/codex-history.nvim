# Codex History

A local terminal and Neovim browser for **Codex, Pi and Claude Code
coding-agent session history**. One Rust core scans provider storage, parses transcripts, builds the
clean chronological prompt/reply view, searches it, and exports Markdown. The
terminal UI and Neovim plugin are thin clients over that shared model.

The program only reads local files. It does not call a model API or send
transcripts over the network.

```text
Codex:  $CODEX_HOME/{sessions,archived_sessions}/**/*.jsonl
Pi:     $PI_CODING_AGENT_SESSION_DIR or $PI_CODING_AGENT_DIR/sessions/**/*.jsonl
Claude: ${CLAUDE_CONFIG_DIR:-~/.claude}/projects/*/*.jsonl
                               │
                    builtin backend registry
          ┌────────────────────┼────────────────────┐
     Codex parser          Pi parser         Claude Code parser
          └────────────────────┼────────────────────┘
                 backend-neutral catalog,
              transcript, clean turns, search,
                    export and UI model
                    ├─ ratatui browser
                    └─ JSON protocol v1 ── Neovim
```

## Features

- Selects Codex, Pi or Claude Code before scanning when the interactive backend
  is omitted.
- Supports explicit `--backend codex`, `--backend pi` and `--backend claude`
  for scripts and users who do not want a picker.
- Groups sessions by their recorded working directory and lazily parses a
  transcript only when needed.
- Shows stored user, assistant text, thinking, tool calls/results, bash
  executions, custom messages/state, summaries, model/settings changes and
  status records in full Pi history. Image data is replaced by placeholders.
- Keeps Codex's existing full-history and clean-turn reconstruction, including
  archived sessions, Remote-style prompts, abort/rollback lifecycle and prompt
  index recovery.
- Builds Pi clean history from the last persisted tree leaf, excluding sibling
  branches and embedded compaction `retainedTail` copies.
- Selects one latest reply per Pi prompt and labels waiting, incomplete,
  interrupted, failed and truncated attempts instead of presenting an earlier
  reply as a successful final.
- Follows Claude Code's uuid tree across compaction and `/branch` sessions,
  shows rewound branches instead of hiding them, and applies the same
  one-latest-reply turn model. Thinking blocks are never shown.
- Uses the same clean events for scoped/global search and structured Markdown
  export. Exports use `codex-…`, `pi-…` or `claude-…` filenames and never
  overwrite files.
- Tolerates unknown records and malformed JSONL lines. Broken Pi ancestry is
  bounded and reported in transcript diagnostics.
- Provides read-only Neovim buffers, Markdown highlighting, native Vim search,
  optional `fzf-lua`, buffer-local navigation and per-buffer backend/config
  routing.

## Install

Rust 1.88 or newer is required.

```bash
cargo install --git https://github.com/ZHDI-1/codex-history.nvim
codex-history
```

For local development:

```bash
cargo run --release
```

The terminal fuzzy picker uses `fzf` and standard `awk` for transcript previews.
Neovim uses `fzf-lua` when available and otherwise falls back to `vim.ui.select`;
`fzf-lua` is not a hard dependency.

## Backends and storage roots

Running `codex-history` with no `--backend` opens a backend-selection page
**before any history scan**. Choose Codex, Pi or Claude Code, then browse workspaces and
sessions. Back from the workspace page returns to the picker. An explicit
backend bypasses the picker and preserves the original workspace-root back
behavior.

```bash
codex-history                         # interactive backend picker
codex-history --backend codex
codex-history --backend pi
codex-history --backend claude
codex-history backends                # JSON backend descriptors; no scan
```

Machine commands remain backward compatible: if `--backend` is omitted,
`catalog`, `transcript`, `search` and `export` use Codex and never prompt.

### Codex root

`--codex-home PATH` takes precedence over `$CODEX_HOME`, which takes precedence
over `~/.codex`. Codex scans `sessions/**/*.jsonl` and, unless `--active-only`
is set, `archived_sessions/**/*.jsonl`.

### Pi roots

`--pi-home` is Pi's **agent/config directory**, not its sessions directory. Its
precedence is:

1. `--pi-home PATH`
2. `$PI_CODING_AGENT_DIR`
3. `~/.pi/agent`

The actual session scan root is resolved independently, in this exact order:

1. `--pi-sessions-dir PATH`
2. `$PI_CODING_AGENT_SESSION_DIR`
3. `<resolved-pi-home>/sessions`

Both Pi's normal nested cwd layout and a flat custom session root are supported
because the scan is recursive.

```bash
codex-history --backend pi --pi-home ~/.pi/agent
codex-history --backend pi --pi-sessions-dir /mnt/history/pi-sessions
PI_CODING_AGENT_SESSION_DIR=/mnt/history/pi-sessions codex-history --backend pi
```

Flags for both provider roots may be supplied before using the interactive
picker; only the selected provider reads its root. `--active-only` affects only
Codex archives. It has no effect on Pi or Claude Code. `--pi-home` still appears
in Pi catalog metadata when an explicit sessions root overrides its `sessions`
directory.

### Claude Code root

`--claude-home` is Claude Code's **config directory**. Its precedence is:

1. `--claude-home PATH`
2. `$CLAUDE_CONFIG_DIR`
3. `~/.claude`

Sessions are read from `<claude-home>/projects/*/*.jsonl`: one directory per
workspace, one file per session. Only files directly inside a project directory
are sessions; per-session `subagents/` and `tool-results/` directories are
skipped. The catalog groups sessions by the first recorded `cwd`, not by the
encoded directory name.

```bash
codex-history --backend claude --claude-home ~/.claude
CLAUDE_CONFIG_DIR=/mnt/history/claude codex-history --backend claude
```

Exports default to the current directory. Override this independently:

```bash
codex-history --export-dir /path/to/exports
```

Use `--full` to make full transcript mode the initial terminal view.

### Gruvbox terminal theme

The terminal browser uses the official Gruvbox medium-contrast palette.
`--theme auto` (the default) queries the terminal foreground/background once
at startup and chooses Gruvbox dark or light. This is startup detection, not
live OS-theme tracking. Detection uses `terminal-colorsaurus` OSC 10/11 queries
with a one-second bound, then uses a valid `COLORFGBG` background index
(including xterm 256-color indices), and finally falls back to dark. `--theme
dark` and `--theme light` skip terminal detection.
Terminal queries and theme-file loading occur only for the interactive browser;
JSON commands never emit detection sequences or fail because of a theme file.

```bash
codex-history --theme auto
codex-history --theme light
codex-history --theme dark --theme-file ~/.config/codex-history/theme.json
```

A theme file is JSON. `common` overrides both variants and the selected
`dark`/`light` object is applied afterward. Unknown sections/roles, non-string
values, and colors other than exactly `#RRGGBB` are errors, so misspellings do
not silently fall back. Every section is optional; the application never
creates or persists this file.

```json
{
  "common": { "accent": "#d79921" },
  "dark": { "background": "#1d2021" },
  "light": { "selection_bg": "#d5c4a1" }
}
```

Supported semantic roles are `foreground`, `background`, `muted`, `border`,
`selection_bg`, `selection_fg`, `accent`, `accent_fg`, `search_bg`,
`search_fg`, `user`, `answer`, `commentary`, `reasoning`, `tool_call`,
`tool_result`, `system`, and `error`.

## Terminal keys

| Key | Action |
| --- | --- |
| `↑` / `↓`, `j` / `k` | Move through lists or scroll a transcript |
| `Enter`, `l` | Select a backend or open a workspace/session |
| `Esc`, `h` | Go back |
| `PgUp` / `PgDn`, `g` / `G` | Page, top, or bottom |
| `/` | Filter the current list or search a transcript |
| `s` | Fzf-search the current scope (including the backend picker) |
| `S` | Search chat lines across all sessions of the selected backend |
| `n` / `N` | Next / previous transcript match |
| `c` | Clear the active filter/search |
| `v`, `f` | Toggle full and clean transcript modes |
| `e` | Export the clean chronological view to Markdown |
| `r` | Refresh the selected catalog or transcript |
| `?` | Help |
| `q`, `Ctrl+C` | Quit |

### Line search and chat previews

Transcript and global fuzzy search show **one non-empty chat line per result**:
`workspace · session title · M2:L21 │ chat text`. Metadata comes first and rows
stay left-aligned so long matches do not scroll it away. Long paths/titles are
shortened in results; the complete metadata is available in the preview.

The preview contains the **entire session in the current clean/full mode**, not
an excerpt. It opens at the highlighted match, with a location marker and line
numbers, and you can scroll through all earlier/later messages. Switching a
result moves the preview, not the original transcript. Previews never mix
sessions or reveal events excluded by the selected mode.

- `Enter`: open the session at that exact line, highlighted and centered nearby.
- `Ctrl-/`: toggle the preview; `Ctrl-U` / `Ctrl-D`: scroll it.
- `Esc`: cancel without moving the original transcript.

The preview sits alongside results on wide screens and below them on narrow
screens. Backend/workspace/session pickers remain navigation lists; `/`, `n`,
and `N` retain their normal in-transcript search behavior.

## Neovim plugin

Neovim 0.10 or newer is required. Install the Rust executable, then put this
repository on `runtimepath`. A `lazy.nvim` example:

```lua
{
  "ZHDI-1/codex-history.nvim",
  build = "cargo install --path . --force",
  cmd = "CodexHistory",
  config = function()
    require("codex_history").setup({
      -- command = "codex-history",
      -- backend = nil, -- nil: picker; "codex", "pi" or "claude": bypass picker
      -- codex_home = "/custom/codex/home",
      -- pi_home = "/custom/pi/agent",
      -- pi_sessions_dir = "/custom/pi/sessions",
      -- claude_home = "/custom/claude/config",
      -- export_dir = "/custom/export/directory",
      -- active_only = false, -- Codex only
      -- open_cmd = "tabnew",
      -- mappings = true,
      -- fzf_lua_opts = {},
      -- theme = "auto", -- "auto", "dark", "light", or false
      -- palette = {
      --   common = { accent = "#d79921" },
      --   dark = { background = "#1d2021" },
      --   light = { selection_bg = "#d5c4a1" },
      -- },
    })
  end,
}
```

Without a plugin manager:

```lua
vim.opt.runtimepath:append("/absolute/path/to/history_exporter")
require("codex_history").setup()
```

Then run `:CodexHistory`. With `backend = nil` (the default), the first buffer
lists options obtained from the Rust `backends` command; no catalog has been
scanned yet. Selecting one loads only that backend. With `backend = "codex"`,
`"pi"` or `"claude"`, the workspace page opens directly.

Each browser buffer snapshots its selected backend and all request/theme options
when it opens. Refresh, navigation, mode changes, scoped/global search and
export continue to use that snapshot even if `setup()` is called again or
another browser buffer is opened with different options.

The default Neovim theme is `auto`: it follows `vim.o.background` when a browser
opens and on `OptionSet background` or `ColorScheme`. It does not set
`background`, install/set a colorscheme, or replace global `Normal`/editor
highlights. Gruvbox definitions live in a per-browser highlight namespace and
are activated only in windows showing that browser, including new splits; the
previous window namespace is restored when leaving or wiping it. Thus concurrent
browser buffers can use forced dark/light/custom snapshots. Set `theme = false`
to retain editor styling while keeping semantic links. `palette` uses the same
`common`/`dark`/`light` sections and role names as terminal JSON; values must be
`#RRGGBB`. Native Markdown/Tree-sitter groups continue to fall back to editor
highlights. Picker appearance remains owned by fzf-lua, and `fzf_lua_opts`
continues to win over plugin defaults.

Browser pages are `nofile`, `modifiable=false`, and `readonly=true`.
Transcripts use the `markdown` filetype and ask Neovim to start its Markdown
Tree-sitter parser. A missing parser does not prevent browsing.

| Neovim key | Action |
| --- | --- |
| `Enter`, `<leader>co` | Select/open the item under the cursor |
| `Backspace`, `<leader>cb` | Go back |
| `<leader>cr` | Refresh current view |
| `<leader>ct` | Toggle full / clean transcript |
| `<leader>ce` | Export clean turns |
| `<leader>cs` | Fuzzy-search current scope |
| `<leader>cS` | Fuzzy-search all sessions in this buffer's backend |
| `/`, `n`, `N` | Native Neovim search |
| `?` | Help |
| `q` | Close browser |

With `fzf-lua`, line search uses its native Neovim buffer preview: Markdown,
line numbers, a match marker, and a scrollbar. `Ctrl-U`/`Ctrl-D` scroll;
`Ctrl-G` returns to the selected match. `F2` focuses the preview for native
`j`/`k`, `g`/`G`, and page navigation; `i` returns to the search input.

Without fzf-lua, `vim.ui.select` lists the lines; selection opens the same full,
read-only transcript preview first. `Enter` jumps to the original match even
if you have scrolled elsewhere; `Esc`/`q` cancels. `fzf_lua_opts` can override
the default layout and preview controls.

The plugin intentionally does not claim direct `l`, `h`, `r`, `v`, `f`, `e`,
`s`, or `S` mappings. Set `mappings = false` to disable its mappings.

Commands are unchanged:

- `:CodexHistory`
- `:CodexHistoryFull`
- `:CodexHistoryAnswers`
- `:CodexHistoryToggle`
- `:CodexHistoryExport [directory]`
- `:CodexHistoryRefresh`
- `:CodexHistoryBack`
- `:CodexHistorySearch`
- `:CodexHistorySearchAll`

Run `:help codex-history` for concise plugin help.

## JSON protocol v1

The Neovim plugin invokes noninteractive commands; all print one JSON value and
do not require a TTY:

```bash
codex-history backends
codex-history [--backend codex|pi|claude] catalog
codex-history [--backend codex|pi|claude] transcript SESSION_ID --mode answers
codex-history [--backend codex|pi|claude] transcript SESSION_ID --mode full
codex-history [--backend codex|pi|claude] search --mode answers
codex-history [--backend codex|pi|claude] search --mode full
codex-history [--backend codex|pi|claude] export SESSION_ID
```

Provider metadata is additive: responses include `backend`, `backend_label` and
backend root fields (`claude_home` and `claude_projects_dir` for Claude Code);
session objects retain existing Codex fields and add `schema_version` for
formats such as Pi. Claude Code reports its CLI version in `cli_version`. Transcript turns expose `outcome`,
`reply_kind`, `reply_id`, `hidden_replies`, and status. The existing `answer_count` remains
the count of answer-classified **full stored events** for Codex protocol
compatibility; `clean_answer_count` is the count selected as successful clean
replies. Search still returns event-level `candidates` with zero-based
`event_index` and original `text`; additive `context_before` / `context_after`
string arrays contain bounded excerpts of adjacent visible messages. The
clients expand each event into line-level results while preserving body-line
offsets for navigation.

## Pi session and clean-history semantics

Pi files start with a `type: "session"` header. Header `version` is the storage
schema version (`1` linear; `2`/`3` tree), not a Pi CLI version. Version 1 is
read as a linear chain. For tree files, every later entry has `id` and
`parentId`. The clean transcript walks parent links from the **last persisted
valid entry** to the root, matching Pi's current-leaf persistence behavior. It
does not use the compacted LLM context view.

Full mode renders semantic records from the whole stored file, including
siblings. Clean mode and export use only the last-leaf ancestry. Compaction
entries remain visible as summaries in full mode, while original ancestral
messages remain eligible for clean turns; `retainedTail` is not materialized a
second time. Missing parents, duplicate IDs and cycles cannot loop forever and
increment `diagnostics.corrupt_ancestry`.

Pi clean turns faithfully use these rules:

1. Every persisted `type: "message"` with `message.role: "user"` starts a
   chronological group. The next user closes it. Assistant messages before the
   first user are ignored. Custom messages, tool results, summaries, settings
   and other entries are not boundaries.
2. Track the last assistant, latest normally completed clean text, latest
   assistant text of any kind, and number of readable text replies in the
   group. Select exactly one latest reply; do not accumulate multiple stopped
   assistant messages.
3. A normal completion requires nonblank clean text, no `toolCall` block, and
   `stopReason: "stop"`. An absent stop reason is accepted only for legacy
   persisted messages. Pending, unknown, tool-use and commentary-only stops are
   incomplete.
4. Text metadata is interpreted only when `textSignature` is a JSON string
   beginning with `{`, parses with `v === 1`, and has phase `commentary` or
   `final_answer`. Only explicitly tagged commentary blocks are removed from a
   completed message. Opaque, malformed, unknown-version and future metadata
   preserves readable text. There is no provider allowlist, so untagged K3 and
   other providers follow the same completion rule.
5. `error`, `aborted` and `length` make the latest attempt failed, interrupted
   or truncated. Its own readable text is labelled partial. If it has no text,
   a prior completion or text may remain only as **Earlier reply**, alongside
   the failure status. A later successful retry clears the failure and replaces
   the partial/earlier output.
6. A prompt with no assistant is waiting. Empty user content is shown as
   `[Empty user message]`; attachments are `[1 image attached]` or
   `[N images attached]`. Base64 image data is never displayed.

The latest persisted `session_info` entry supplies the catalog title (an empty
name clears it). It is metadata, never a synthetic prompt.

### Intentional chronological limitations

This view is chronological grouping, **not task-completion detection**. Pi does
not persist enough information to infer every higher-level workflow boundary:

- An extension's `sendUserMessage` produces a normal persisted user message and
  therefore starts a new group.
- A background answer persisted after a later user prompt belongs to that later
  chronological group, even if conceptually triggered by the earlier prompt.
- Navigating to another live tree branch without appending an entry does not
  persist the chosen leaf. An offline reader can only follow the last persisted
  leaf represented by the file.
- External importers that actually discard records cannot be reconstructed.

## Claude Code session and clean-history semantics

Each line of a session file is one record. Records with `uuid` and
`parentUuid` form a tree; title, mode and cost records without a `uuid` are
metadata. Subagent records marked `isSidechain` are ignored.

**Active path.** The clean view walks parent links from the **last uuid record**
in the file back to the root. A `compact_boundary` record has a null
`parentUuid`; the walk follows its `logicalParentUuid` to the record before the
compaction, so pre-compaction turns stay in the clean view and compaction counts
in `diagnostics.compacted_windows`.

**Branched sessions.** `/branch` writes a new file whose records carry
`forkedFrom.sessionId` and copy the parent's records with the same uuids. When
the walk leaves the file, it continues in the parent session's file in the same
directory and drops records whose uuid it already included. A branch of a
compacted session copies the compaction's preserved tail after the summary, so
the boundary's `logicalParentUuid` points back to a record already walked in
that file; that also counts as leaving the file. In a file without a branch
parent, a loop or a missing parent increments `diagnostics.corrupt_ancestry`.

**Rewound branches.** A sibling subtree off the active path counts as rewound
only if it contains a prompt the user typed. Siblings that only hold parallel
tool calls, tool results or system records do not count. Full mode shows every
record of the session's own file in file order, plus the active-path records
and sibling subtrees from parent files, and titles rewound records
`Rewound branch`. The clean view adds one `Rewound branch` summary event at
each fork point, listing the first prompt of each rewound branch. Siblings are
read only from the file in which the walk passed the fork point, so a parent
session's own continuation after the branch point is not attached to the
branch. `diagnostics.rolled_back_turns` counts rewound prompts.

**Turns.** A user record is a prompt when it is not `isMeta`, not
`isCompactSummary`, contains no `tool_result`, and is not one of these markers:

- `<command-name>` marks a slash command, shown as `/name args`. It is dropped
  from the clean view when its next record is `<local-command-stdout>`;
  otherwise it opens a turn.
- A text starting with `[Request interrupted by user` marks the turn as
  aborted. Its own partial reply stays readable; a later assistant message in
  the same turn clears the interruption.
- `<task-notification>` is a notification, not a prompt, and does not open a
  turn.

Rows that share `message.id` form one assistant message. `end_turn` or
`stop_sequence` means completed, `tool_use` means more work followed,
`max_tokens` means truncated, `refusal` and `isApiErrorMessage` mean failed.
Older versions record no `stop_reason`; their text without tool calls counts as
completed. Reply selection, earlier-reply labelling and waiting/incomplete
status follow the same rules as the Pi clean view. API error text becomes the
turn status rather than a reply.

**Metadata.** The session title is the latest `custom-title`, else the latest
`ai-title`, else the first prompt. The workspace is the first `cwd`; the version
is the first `version` field. A branch's start time is its first record not
copied from the parent. Thinking blocks are left out of both views, and image
data is replaced by placeholders.

## Codex transcript compatibility

Codex's parser remains discriminator-based rather than tied to one rigid schema.
It uses `session_meta` for catalog identity, `response_item` for semantic
messages/tools/reasoning, `event_msg` for clean user text and lifecycle, and
`compacted` markers. `history.jsonl` remains only a fallback prompt index;
duplicate rows are not extra turns. Nearby duplicate event streams are merged,
turn IDs are preferred over sequence fallback, and abort/rollback/in-progress
status remains visible in clean mode. Unknown records are ignored and malformed
lines are counted.

Reasoning stored by Codex only in encrypted form cannot be decoded; full mode
marks it rather than inventing text.

## Adding a backend

1. Add a parser module under `src/backends/` implementing `HistoryBackend` from
   `src/backend.rs`: `metadata()`, `scan()`, and `load_transcript()`.
2. Return shared `SessionSummary`/`Transcript` values, including both full events
   and the backend's clean turns/events. Use `store::group_sessions()` for grouping.
3. Register its descriptor and factory in `BUILTIN_BACKENDS`. CLI backend choices,
   the terminal picker, and Neovim's `backends` response derive from this registry.
4. Add any storage options to `BackendOptions` and the CLI/Neovim configuration,
   plus synthetic parser and protocol tests. Shared search, rendering, and export
   should not need new parser-specific branches.

## Development

```bash
cargo fmt --check
cargo test --all-targets
cargo check --release
stylua --check lua plugin tests/nvim_smoke.lua tests/nvim_async.lua tests/nvim_theme.lua
cargo build
nvim --headless -u NONE -l tests/nvim_smoke.lua
nvim --headless -u NONE -l tests/nvim_async.lua
nvim --headless -u NONE -l tests/nvim_search.lua
nvim --headless -u NONE -l tests/nvim_theme.lua

# Optional integration check with an installed fzf-lua (also try PREVIEW_TEST_COLUMNS=80):
FZF_LUA_ROOT=/path/to/fzf-lua nvim --headless -u NONE -l tests/nvim_fzf_preview.lua
```

Tests use only synthetic checked-in fixtures. Pi filter tests are self-contained
Rust tests and do not require the external clean-history extension at runtime.
The Claude Code fixture under `tests/fixtures/claude-home` covers compaction, a
rewound branch, parallel tool calls and a `/branch` session.
