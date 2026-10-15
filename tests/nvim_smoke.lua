local root = vim.env.CODEX_HISTORY_ROOT or vim.fn.getcwd()
local command = vim.env.CODEX_HISTORY_BACKEND or (root .. "/target/debug/codex-history")
local codex_fixture = root .. "/tests/fixtures/codex-home"
local pi_fixture = root .. "/tests/fixtures/pi-sessions"
local claude_fixture = root .. "/tests/fixtures/claude-home"
local export_dir = vim.fn.tempname()
local fzf_calls = {}

package.preload["fzf-lua"] = function()
  return {
    fzf_exec = function(entries, opts)
      fzf_calls[#fzf_calls + 1] = { entries = entries, opts = opts }
      opts.fn_selected({ entries[1] }, opts)
    end,
  }
end

assert(vim.fn.executable(command) == 1, "build the codex-history binary before this test")
assert(vim.fn.mkdir(export_dir, "p") == 1, "could not create temporary export directory")

vim.opt.runtimepath:append(root)
local history = require("codex_history")

local function lines(buf)
  return vim.api.nvim_buf_get_lines(buf or 0, 0, -1, false)
end

local function buffer_contains(buf, needle)
  for _, line in ipairs(lines(buf)) do
    if line:find(needle, 1, true) then
      return true
    end
  end
  return false
end

local function wait_contains(buf, needle, message)
  assert(
    vim.wait(5000, function()
      return vim.api.nvim_buf_is_valid(buf) and buffer_contains(buf, needle)
    end, 20),
    message or ("buffer did not contain " .. needle)
  )
end

local function line_with(buf, needle)
  for index, line in ipairs(lines(buf)) do
    if line:find(needle, 1, true) then
      return index
    end
  end
  error("could not find line containing: " .. needle)
end

local function activate(buf, needle)
  vim.api.nvim_win_set_buf(0, buf)
  vim.api.nvim_win_set_cursor(0, { line_with(buf, needle), 0 })
  vim.api.nvim_feedkeys(vim.keycode("<CR>"), "x", false)
end

local function assert_read_only(buf)
  assert(vim.bo[buf].modifiable == false)
  assert(vim.bo[buf].readonly == true)
end

local function assert_buffer_map(buf, lhs)
  local previous = vim.api.nvim_get_current_buf()
  vim.api.nvim_set_current_buf(buf)
  local mapping = vim.fn.maparg(lhs, "n", false, true)
  assert(type(mapping) == "table" and mapping.buffer == 1, "missing buffer mapping: " .. lhs)
  vim.api.nvim_set_current_buf(previous)
end

-- backend=nil opens a provider picker before a catalog request.
history.setup({
  command = command,
  backend = nil,
  codex_home = codex_fixture,
  pi_sessions_dir = pi_fixture,
  export_dir = export_dir,
  open_cmd = "enew",
})
vim.cmd("CodexHistory")
local picker_buf = vim.api.nvim_get_current_buf()
wait_contains(picker_buf, "3 backends", "backend picker did not render")
assert(buffer_contains(picker_buf, "Codex"))
assert(buffer_contains(picker_buf, "Pi"))
assert(vim.bo[picker_buf].filetype == "codex-history")
assert_read_only(picker_buf)

local leader = vim.g.mapleader or "\\"
for _, lhs in ipairs({
  "<CR>",
  "<BS>",
  "q",
  "?",
  leader .. "co",
  leader .. "cb",
  leader .. "cr",
  leader .. "ct",
  leader .. "ce",
  leader .. "cs",
  leader .. "cS",
}) do
  assert_buffer_map(picker_buf, lhs)
end
for _, lhs in ipairs({ "l", "h", "r", "v", "f", "e", "s", "S" }) do
  local mapping = vim.fn.maparg(lhs, "n", false, true)
  assert(
    type(mapping) ~= "table" or mapping.buffer ~= 1,
    "unexpected direct buffer mapping: " .. lhs
  )
end

-- Codex selection, navigation, modes, search and export.
activate(picker_buf, "Codex")
wait_contains(picker_buf, "2 sessions", "Codex workspace catalog did not render")
assert(buffer_contains(picker_buf, "CODEX HISTORY"))
activate(picker_buf, "demo")
assert(buffer_contains(picker_buf, "Build the demo, please."), "Codex sessions did not render")
activate(picker_buf, "Build the demo, please.")
wait_contains(picker_buf, "HUMAN TURNS", "Codex clean transcript did not render")
assert(vim.bo[picker_buf].filetype == "markdown")
assert_read_only(picker_buf)

vim.cmd("CodexHistoryFull")
wait_contains(picker_buf, "FULL TRANSCRIPT", "Codex full mode did not render")
vim.cmd("CodexHistoryAnswers")
wait_contains(picker_buf, "HUMAN TURNS", "Codex answers mode did not return")

vim.cmd("CodexHistorySearch")
assert(
  vim.wait(5000, function()
    return #fzf_calls == 1
  end, 20),
  "Codex scoped search did not run"
)
assert(#fzf_calls[1].entries == 7, "Codex scoped search ignored clean mode")
assert(fzf_calls[1].opts.fzf_opts["--with-nth"] == "2")
assert(fzf_calls[1].opts.fzf_opts["--nth"] == "1")
assert(type(fzf_calls[1].opts.previewer) == "function")
vim.cmd("CodexHistorySearchAll")
assert(
  vim.wait(5000, function()
    return #fzf_calls == 2
  end, 20),
  "Codex global search did not run"
)
assert(#fzf_calls[2].entries == 9, "Codex global search candidate count changed")
wait_contains(picker_buf, "HUMAN TURNS", "Codex global selection did not reopen transcript")

vim.cmd("CodexHistoryExport")
assert(
  vim.wait(5000, function()
    return #vim.fn.glob(export_dir .. "/codex-*.md", false, true) == 1
  end, 20),
  "Codex editor export was not created"
)

-- Back from an unspecified backend returns to the provider picker.
vim.cmd("CodexHistoryBack")
assert(vim.bo[picker_buf].filetype == "codex-history")
vim.cmd("CodexHistoryBack")
vim.cmd("CodexHistoryBack")
assert(vim.api.nvim_buf_is_valid(picker_buf), "picker-backed browser closed at its root")
assert(buffer_contains(picker_buf, "3 backends"), "back did not return to backend picker")

-- Select Pi in the same buffer and route every action through Pi.
activate(picker_buf, "Pi")
wait_contains(picker_buf, "/work/pi", "Pi workspace catalog did not render")
assert(buffer_contains(picker_buf, "PI HISTORY"))
activate(picker_buf, "/work/pi")
assert(buffer_contains(picker_buf, "Named Pi session"), "Pi session list did not render")
activate(picker_buf, "Named Pi session")
wait_contains(picker_buf, "Earlier assistant reply", "Pi clean transcript did not render")
assert(buffer_contains(picker_buf, "No assistant reply recorded."))
assert(not buffer_contains(picker_buf, "Sibling answer"))
assert(vim.bo[picker_buf].filetype == "markdown")

vim.cmd("CodexHistoryFull")
wait_contains(picker_buf, "Sibling answer", "Pi full mode did not include stored sibling history")
assert(buffer_contains(picker_buf, "Readable thought"))
vim.cmd("CodexHistoryAnswers")
wait_contains(picker_buf, "Earlier assistant reply", "Pi clean mode did not return")
assert(not buffer_contains(picker_buf, "Sibling answer"))

vim.cmd("CodexHistorySearch")
assert(
  vim.wait(5000, function()
    return #fzf_calls == 3
  end, 20),
  "Pi scoped search did not run"
)
assert(#fzf_calls[3].entries == 8, "Pi scoped search did not expand clean events into lines")
vim.cmd("CodexHistorySearchAll")
assert(
  vim.wait(5000, function()
    return #fzf_calls == 4
  end, 20),
  "Pi global search did not run"
)
assert(#fzf_calls[4].entries == 8, "Pi global search routed to the wrong backend or lost lines")
wait_contains(picker_buf, "PI HISTORY", "Pi global selection routed to another backend")

vim.cmd("CodexHistoryExport")
assert(
  vim.wait(5000, function()
    return #vim.fn.glob(export_dir .. "/pi-*.md", false, true) == 1
  end, 20),
  "Pi editor export was not created"
)

-- Explicit backends bypass the picker. Each buffer snapshots setup options, so
-- later setup calls cannot reroute refresh/search/export in an existing buffer.
history.setup({
  command = command,
  backend = "codex",
  codex_home = codex_fixture,
  pi_sessions_dir = root .. "/does-not-exist-pi",
  open_cmd = "tabnew",
})
vim.cmd("CodexHistory")
local codex_buf = vim.api.nvim_get_current_buf()
local codex_win = vim.api.nvim_get_current_win()
wait_contains(codex_buf, "2 sessions", "explicit Codex backend did not bypass picker")
assert(not buffer_contains(codex_buf, "3 backends"))

history.setup({
  command = command,
  backend = "pi",
  codex_home = root .. "/does-not-exist-codex",
  pi_sessions_dir = pi_fixture,
  open_cmd = "tabnew",
})
vim.cmd("CodexHistory")
local pi_buf = vim.api.nvim_get_current_buf()
local pi_win = vim.api.nvim_get_current_win()
wait_contains(pi_buf, "/work/pi", "explicit Pi backend did not bypass picker")
assert(not buffer_contains(pi_buf, "3 backends"))

history.setup({
  command = command,
  backend = "claude",
  claude_home = claude_fixture,
  open_cmd = "tabnew",
})
vim.cmd("CodexHistory")
local claude_buf = vim.api.nvim_get_current_buf()
wait_contains(claude_buf, "/work/claude", "explicit Claude Code backend did not bypass picker")
assert(buffer_contains(claude_buf, "CLAUDE CODE HISTORY"))
activate(claude_buf, "/work/claude")
wait_contains(claude_buf, "Parser session", "Claude Code session list did not render")
activate(claude_buf, "Parser session")
wait_contains(claude_buf, "Rewound branch", "Claude Code clean transcript did not render")
assert(not buffer_contains(claude_buf, "Deleted everything."))
vim.cmd("CodexHistoryFull")
wait_contains(
  claude_buf,
  "Deleted everything.",
  "Claude Code full mode did not show the rewound branch"
)

-- Replace global setup with unusable roots, then refresh both old buffers.
history.setup({
  command = command,
  backend = "pi",
  codex_home = root .. "/new-empty-codex-root",
  pi_sessions_dir = root .. "/new-empty-pi-root",
  open_cmd = "tabnew",
})
vim.api.nvim_set_current_win(codex_win)
vim.cmd("CodexHistoryRefresh")
wait_contains(codex_buf, "2 sessions", "Codex buffer lost its request snapshot")
assert(buffer_contains(codex_buf, "CODEX HISTORY"))
vim.api.nvim_set_current_win(pi_win)
vim.cmd("CodexHistoryRefresh")
wait_contains(pi_buf, "/work/pi", "Pi buffer lost its request snapshot")
assert(buffer_contains(pi_buf, "PI HISTORY"))

-- At an explicit backend's workspace root, Back keeps the historical behavior:
-- close the browser instead of introducing the backend picker.
vim.api.nvim_set_current_win(codex_win)
vim.cmd("CodexHistoryBack")
assert(not vim.api.nvim_buf_is_valid(codex_buf), "explicit backend root unexpectedly opened picker")

assert(vim.fn.delete(export_dir, "rf") == 0, "could not remove temporary export directory")
print("Neovim backend picker and routing smoke test passed")
vim.cmd("qa!")
