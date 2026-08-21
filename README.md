# Codex History

A fast terminal and Neovim browser for local Codex sessions. Both interfaces
share one Rust backend that groups sessions by workspace, opens complete
transcripts, switches to a clean prompt-and-answer view, and exports that clean
history as Markdown.

```text
Codex home
  ├─ history.jsonl ───────────────> typed prompt index
  └─ sessions/**/*.jsonl ─────────> workspace + session catalog
                                         │
                                         └─ shared Rust backend
                                              ├─ ratatui interface
                                              ├─ JSON protocol ──> Neovim interface
                                              └─ prompts + final answers ──> Markdown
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
- Shows only the human user's typed prompt and that turn's final assistant
  answer in clean mode. Internal delegated prompts, progress messages,
  reasoning, and tools are excluded.
- Exports the same clean view to structured Markdown with one section per turn.
- Never overwrites an existing export; a numeric suffix is chosen when needed.
- Tolerates unknown event types, malformed JSONL records, missing prompt indexes,
  missing archived directories, and sessions written by older formats.
- Supports list filters, transcript search, mouse-wheel scrolling, responsive
  detail panels, and safe terminal restoration after ordinary errors or panics.
- Includes an asynchronous, read-only Neovim browser with native Vim search,
  buffer-local navigation, transcript-mode commands, and export commands.

## Install and run

Rust 1.88 or newer is required.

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
| `Enter`, `l` | Open the workspace or session under the cursor |
| `Backspace`, `h` | Go back |
| `r` | Refresh the current view |
| `v`, `f` | Toggle full and answers-only transcript modes |
| `e` | Export prompts + final answers |
| `/`, `n`, `N` | Use native Neovim search |
| `?` | Open help |
| `q` | Close the browser |

The same actions are available as commands:

- `:CodexHistoryFull`
- `:CodexHistoryAnswers`
- `:CodexHistoryToggle`
- `:CodexHistoryExport [directory]`
- `:CodexHistoryRefresh`
- `:CodexHistoryBack`

Run `:help codex-history` for the complete plugin help.

## Editor backend protocol

The Neovim plugin invokes three non-interactive commands. They print versioned
JSON and do not require a TTY:

```bash
codex-history catalog
codex-history transcript SESSION_ID --mode answers
codex-history transcript SESSION_ID --mode full
codex-history export SESSION_ID
```

This keeps parsing and clean-turn classification in Rust instead of duplicating
Codex's evolving JSONL rules in Lua. It also gives other editor integrations a
small backend they can reuse.

## Transcript compatibility

Codex's on-disk event format can evolve, so the parser is intentionally
discriminator-based rather than tied to one fully deserialized schema. Known
events are rendered semantically and unknown records are ignored. Malformed
records are counted and reported in the transcript footer without hiding the
rest of the session.

The clean view uses `history.jsonl` to identify prompts actually typed by the
human user. It then associates final answers through the recorded turn ID,
falling back to event order for older records. If the prompt index is absent,
the parser falls back to user-role message content so older histories remain
usable.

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
primary/subagent identity, internal delegated prompts, both transcript modes,
the editor JSON protocol, final-answer pairing, and non-overwriting exports. A
headless Neovim smoke test additionally covers workspace/session navigation,
both mode commands, read-only buffers, and editor-triggered export.
