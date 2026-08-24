local root = vim.env.CODEX_HISTORY_ROOT or vim.fn.getcwd()
local backend = vim.env.CODEX_HISTORY_BACKEND or (root .. "/target/debug/codex-history")
local fixture = root .. "/tests/fixtures/codex-home"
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

assert(vim.fn.executable(backend) == 1, "build the codex-history binary before this test")
assert(vim.fn.mkdir(export_dir, "p") == 1, "could not create temporary export directory")

vim.opt.runtimepath:append(root)
require("codex_history").setup({
  command = backend,
  codex_home = fixture,
  open_cmd = "enew",
})
vim.cmd("CodexHistory")

assert(
  vim.wait(5000, function()
    return vim.api.nvim_buf_line_count(0) == 7
  end, 20),
  "workspace catalog did not render"
)
assert(vim.bo.filetype == "codex-history")
assert(vim.bo.modifiable == false)
assert(vim.bo.readonly == true)

local function assert_buffer_map(lhs)
  local mapping = vim.fn.maparg(lhs, "n", false, true)
  assert(type(mapping) == "table" and mapping.buffer == 1, "missing buffer mapping: " .. lhs)
end

local leader = vim.g.mapleader or "\\"
local expected_mappings = {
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
}
for _, lhs in ipairs(expected_mappings) do
  assert_buffer_map(lhs)
end
for _, lhs in ipairs({ "l", "h", "r", "v", "f", "e", "s", "S" }) do
  local mapping = vim.fn.maparg(lhs, "n", false, true)
  assert(type(mapping) ~= "table" or mapping.buffer ~= 1, "unexpected direct buffer mapping: " .. lhs)
end

vim.api.nvim_win_set_cursor(0, { 5, 0 })
vim.api.nvim_feedkeys(vim.keycode("<CR>"), "x", false)
assert(vim.api.nvim_buf_get_lines(0, 0, 1, false)[1]:find("demo"), "session list did not render")

vim.api.nvim_win_set_cursor(0, { 6, 0 })
vim.api.nvim_feedkeys(vim.keycode("<CR>"), "x", false)
assert(
  vim.wait(5000, function()
    return (vim.api.nvim_buf_get_lines(0, 2, 3, false)[1] or ""):find("HUMAN TURNS") ~= nil
  end, 20),
  "answers-only transcript did not render"
)
assert(vim.bo.filetype == "markdown", "transcript did not enable Markdown highlighting")
assert(vim.bo.modifiable == false)
assert(vim.bo.readonly == true)

vim.cmd("CodexHistoryFull")
assert(
  vim.wait(5000, function()
    return (vim.api.nvim_buf_get_lines(0, 2, 3, false)[1] or ""):find("FULL TRANSCRIPT") ~= nil
  end, 20),
  "full transcript did not render"
)

vim.cmd("CodexHistoryAnswers")
assert(
  vim.wait(5000, function()
    return (vim.api.nvim_buf_get_lines(0, 2, 3, false)[1] or ""):find("HUMAN TURNS") ~= nil
  end, 20),
  "answers-only mode did not return"
)

vim.cmd("CodexHistorySearch")
assert(vim.wait(5000, function()
  return #fzf_calls == 1
end, 20), "scoped fzf-lua search did not run")
assert(#fzf_calls[1].entries == 7, "scoped search ignored the clean transcript mode")
assert(fzf_calls[1].opts.fzf_opts["--with-nth"] == "2", "picker metadata was not hidden")

vim.cmd("CodexHistorySearchAll")
assert(vim.wait(5000, function()
  return #fzf_calls == 2
end, 20), "global fzf-lua search did not run")
assert(#fzf_calls[2].entries == 9, "global search did not include every clean session event")
assert(vim.wait(5000, function()
  return (vim.api.nvim_buf_get_lines(0, 2, 3, false)[1] or ""):find("HUMAN TURNS") ~= nil
end, 20), "global search selection did not open its transcript")

vim.cmd("CodexHistoryExport " .. vim.fn.fnameescape(export_dir))
assert(
  vim.wait(5000, function()
    return #vim.fn.glob(export_dir .. "/*.md", false, true) == 1
  end, 20),
  "editor export was not created"
)

vim.cmd("CodexHistoryBack")
assert(vim.bo.filetype == "codex-history", "session list did not restore its filetype")

assert(vim.fn.delete(export_dir, "rf") == 0, "could not remove temporary export directory")
print("Neovim smoke test passed")
vim.cmd("qa!")
