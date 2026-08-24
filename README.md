# Codex History

A fast terminal and Neovim browser for local Codex sessions. Both interfaces
share one Rust backend that groups sessions by workspace, opens complete
transcripts, reconstructs clean human turns (including interrupted Remote
turns), and exports that clean history as Markdown.

```text
Codex home
  ├─ sessions/**/*.jsonl ─────────> authoritative events + turn lifecycle
  └─ history.jsonl ───────────────> fallback prompt index + consistency check
                                         │
                                         └─ shared Rust backend
                                              ├─ ratatui interface
                                              ├─ JSON protocol ──> Neovim interface
                                              └─ reconstructed turns ──> Markdown
```

The app reads session files locally. It does not call an API or send transcript
content over the network.

## Features

- Groups every active and archived Codex session by its recorded working
  directory.
- Keeps startup light by indexing metadata first and parsing a transcript only
  when it is opened.
- Shows user, developer, progress, readable reasoning, tool-call, tool-result,
  system, and final-answer events in full mode.
- Shows human prompts and final answers in clean mode. Aborted, rolled-back, and
  still-running turns retain their latest partial assistant output and an
  explicit status instead of disappearing.
- Excludes internal delegated prompts, developer context, reasoning, and tools
  from clean mode while retaining them in full mode.
- Exports the same clean view to structured Markdown with one section per turn.
- Never overwrites an existing export; a numeric suffix is chosen when needed.
- Tolerates unknown event types, malformed JSONL records, missing prompt indexes,
  missing archived directories, and sessions written by older formats.
- Supports list filters, transcript search, mouse-wheel scrolling, responsive
  detail panels, and safe terminal restoration after ordinary errors or panics.
- Provides scoped and global fzf pickers. Scoped search respects the current
  list filter or clean/full transcript mode; global search scans every session
  using the current transcript mode.
- Includes an asynchronous, read-only Neovim browser with native Vim search,
  buffer-local navigation, transcript-mode commands, and export commands.

## Install and run

Rust 1.88 or newer is required.

The terminal fuzzy picker requires the `fzf` executable. Neovim uses
`fzf-lua` when available and falls back to `vim.ui.select`, so `fzf-lua` remains
an optional integration rather than a hard plugin dependency.

```bash
cargo install --git https://github.com/ZHDI-1/codex-history.nvim
codex-history
```

For local development:

```bash
cargo run --release
```

By default, Codex History reads `$CODEX_HOME`, falling back to `~/.codex`, and
writes exports to the current directory. Override either location when needed:

```bash
codex-history \
  --codex-home /path/to/codex-data \
  --export-dir /path/to/exports
```

Use `--active-only` to omit `archived_sessions`, or `--full` to make the full
transcript the initial view.

## Terminal keys

| Key | Action |
| --- | --- |
| `↑` / `↓`, `j` / `k` | Move through lists or scroll a transcript |
| `Enter`, `l` | Open the selected workspace or session |
| `Esc`, `h` | Go back |
| `PgUp` / `PgDn`, `g` / `G` | Page, jump to top, or jump to bottom |
| `/` | Filter the current list or search a transcript |
| `s` | Fzf-search the current filtered scope |
| `S` | Fzf-search events across all sessions |
| `n` / `N` | Move to the next or previous transcript match |
| `c` | Clear the active filter or search |
| `v`, `f` | Toggle full transcript and prompts + final answers |
| `e` | Export prompts + final answers to Markdown |
| `r` | Refresh the catalog or reload the current transcript |
| `?` | Open the built-in help |
| `q`, `Ctrl+C` | Quit |

## Neovim plugin

Neovim 0.10 or newer is required. Install the Rust binary first, then put this
repository on Neovim's runtime path. For a local `lazy.nvim` setup:

```lua
{
  "ZHDI-1/codex-history.nvim",
  build = "cargo install --path . --force",
  cmd = "CodexHistory",
  config = function()
    require("codex_history").setup({
      -- command = "codex-history",
      -- codex_home = "/custom/codex/home",
      -- export_dir = "/custom/export/directory",
      -- active_only = false,
      -- open_cmd = "tabnew",
      -- mappings = true,
      -- fzf_lua_opts = {}, -- merged into the scoped/global picker options
    })
  end,
}
```

Without a plugin manager, append the repository to `runtimepath` and call
`setup()` from `init.lua`:

```lua
vim.opt.runtimepath:append("/absolute/path/to/history_exporter")
require("codex_history").setup()
```

Open it with `:CodexHistory`. Every page is an ordinary `nofile` buffer with
`modifiable=false` and `readonly=true`. Transcript pages use the `markdown`
filetype and ask Neovim to start its Markdown Tree-sitter parser, so prompts,
final answers, and fenced code receive native Markdown highlighting. If the
parser is not installed, the browser remains usable and falls back gracefully.

| Neovim key | Action |
| --- | --- |
| `Enter`, `<leader>co` | Open the workspace or session under the cursor |
| `Backspace`, `<leader>cb` | Go back |
| `<leader>cr` | Refresh the current view |
| `<leader>ct` | Toggle full and clean-turn transcript modes |
| `<leader>ce` | Export reconstructed human turns |
| `<leader>cs` | Fzf-search the current scope |
| `<leader>cS` | Fzf-search all sessions |
| `/`, `n`, `N` | Use native Neovim search |
| `?` | Open help |
| `q` | Close the browser |

The plugin intentionally does not claim direct `l`, `h`, `r`, `v`, `f`, `e`,
`s`, or `S` mappings. Set `mappings = false` to disable all plugin mappings.

The same actions are available as commands:

- `:CodexHistoryFull`
- `:CodexHistoryAnswers`
- `:CodexHistoryToggle`
- `:CodexHistoryExport [directory]`
- `:CodexHistoryRefresh`
- `:CodexHistoryBack`
- `:CodexHistorySearch`
- `:CodexHistorySearchAll`

Run `:help codex-history` for the complete plugin help.

## Editor backend protocol

The Neovim plugin invokes three non-interactive commands. They print versioned
JSON and do not require a TTY:

```bash
codex-history catalog
codex-history transcript SESSION_ID --mode answers
codex-history transcript SESSION_ID --mode full
codex-history search --mode answers
codex-history search --mode full
codex-history export SESSION_ID
```

The `search` command emits global fuzzy-search candidates; it deliberately
applies the same full/clean event selection used by an opened transcript. This
keeps parsing and clean-turn classification in Rust instead of duplicating
Codex's evolving JSONL rules in Lua. Transcript responses also include
`turn_count` and a `diagnostics` object for index duplicates, recovered prompts,
aborted/rolled-back turns, and compacted windows.

## Transcript compatibility

Codex's on-disk event format can evolve, so the parser is discriminator-based
rather than tied to one fully deserialized schema. Every file is JSON Lines:
one JSON object per line, normally with top-level `timestamp`, `type`, and
`payload` fields. The records currently used are:

- `session_meta`: session ID, start time, working directory, source, CLI
  version, and subagent identity. This drives the catalog.
- `response_item`: semantic conversation items. Message items contain `role`,
  `content[]`, and sometimes `phase`; reasoning and tool items use their own
  payload shapes. A turn ID may be carried in
  `internal_chat_message_metadata_passthrough.turn_id`.
- `event_msg`: a second event stream containing `user_message` and
  `agent_message`, plus lifecycle records such as `task_started`,
  `task_complete`, `turn_aborted`, and `thread_rolled_back`.
- `compacted`: marks a context-window replacement. Earlier JSONL records are
  still present and remain visible in full mode.

`history.jsonl` is not a transcript. Each usable row is a small prompt-index
entry with `session_id`, Unix-seconds `ts`, and `text`. Remote/steering flows can
write the same text more than once, so its row count must not be treated as the
number of conversation turns.

The current clean-view filter works in this order:

1. Parse `sessions/**/*.jsonl` as the authoritative append-only event stream.
2. Use rollout `event_msg.user_message` records as evidence of human input and
   match them to corresponding user-role `response_item` records. The latter
   supplies the turn ID; the former supplies the clean text without injected
   context.
3. Consume one matching `history.jsonl` row as a consistency check. Repeated
   index rows are counted and ignored. An unmatched index prompt is recovered
   only as a fallback.
4. Deduplicate nearby `event_msg`/`response_item` copies with the same semantic
   kind and text, then group prompts by turn ID. Sequence fallback is used only
   for older events that have no turn ID.
5. Attach final answers to their turn. If a turn was aborted, rolled back, or
   left in progress without a final answer, keep its latest commentary as
   partial output and add a visible status event.
6. Omit developer/system context, unmatched internal user messages, reasoning,
   and tools from clean mode. Full mode keeps the semantic rollout events and
   lifecycle markers.

Known records are rendered semantically, unknown records are ignored, and
malformed lines are counted without hiding the rest of the session.

Reasoning content that Codex stores only in encrypted form cannot be decoded by
this app; full mode marks those reasoning steps instead of pretending their text
is available.

## Development

```bash
cargo fmt --check
cargo test --all-targets
cargo check --release
stylua --check lua plugin tests/nvim_smoke.lua
cargo build && nvim --headless -u NONE -l tests/nvim_smoke.lua
```

The integration fixture covers metadata scanning, malformed-record recovery,
primary/subagent identity, duplicate event streams, duplicated prompt-index
rows, Remote-style steering, abort/rollback lifecycle, compaction, partial
output, both transcript modes, the editor JSON protocol, final-answer pairing,
and non-overwriting exports. A headless Neovim smoke test additionally covers
workspace/session navigation, buffer-local keymaps, both mode commands,
read-only buffers, and editor-triggered export.
