-- Optional integration check against a real fzf-lua installation (no picker mocks).
-- FZF_LUA_ROOT=/path/to/fzf-lua nvim --headless -u NONE -l tests/nvim_fzf_preview.lua
local root = vim.env.CODEX_HISTORY_ROOT or vim.fn.getcwd()
assert(vim.env.FZF_LUA_ROOT, "set FZF_LUA_ROOT to a real fzf-lua checkout")
vim.opt.runtimepath:append(root)
vim.opt.runtimepath:append(vim.env.FZF_LUA_ROOT)
vim.o.columns = tonumber(vim.env.PREVIEW_TEST_COLUMNS) or 140
vim.o.lines = 24
local fzf = require("fzf-lua")
fzf.setup({})
local history = require("codex_history")
history.setup({
  command = vim.env.CODEX_HISTORY_BACKEND or (root .. "/target/debug/codex-history"),
  backend = "codex",
  codex_home = root .. "/tests/fixtures/codex-home",
  open_cmd = "enew",
  fzf_lua_opts = { query = "partial", winopts = { height = 0.95, width = 0.95 } },
})
history.open()
local source = vim.api.nvim_get_current_buf()
assert(vim.wait(5000, function()
  return table
    .concat(vim.api.nvim_buf_get_lines(source, 0, -1, false), "\n")
    :find("2 sessions", 1, true)
end, 20))
history.search_all()
local win, previewer
local function wait_match(text)
  assert(
    vim.wait(5000, function()
      win = fzf.utils.fzf_winobj()
      previewer = win and win._previewer
      if
        not previewer
        or not previewer.preview_bufnr
        or not vim.api.nvim_buf_is_valid(previewer.preview_bufnr)
      then
        return false
      end
      local cursor = vim.api.nvim_win_get_cursor(win.preview_winid)[1]
      local lines = vim.api.nvim_buf_get_lines(previewer.preview_bufnr, 0, -1, false)
      return lines[cursor] and lines[cursor]:find(text, 1, true)
    end, 20),
    "native preview missing match: " .. text
  )
end
local function contents()
  return table.concat(vim.api.nvim_buf_get_lines(previewer.preview_bufnr, 0, -1, false), "\n")
end
wait_match("I found a partial lead.")
assert(contents():find("The demo is ready.", 1, true), "earlier chat omitted")
assert(contents():find("Codex rolled this turn back.", 1, true), "later chat omitted")
assert(vim.wo[win.preview_winid].number, "missing native line numbers")
assert(vim.bo[previewer.preview_bufnr].readonly and not vim.bo[previewer.preview_bufnr].modifiable)
local job = assert(vim.b[win.fzf_bufnr].terminal_job_id)
local query = "partial"
local function query_to(value)
  vim.api.nvim_chan_send(job, string.rep("\127", #query) .. value)
  query = value
end

-- No-result clearing must not leave a blank cached buffer on the next match.
query_to("zzzz-no-match")
assert(
  vim.wait(3000, function()
    return not previewer.preview_bufnr
      or not vim.api.nvim_buf_is_valid(previewer.preview_bufnr)
      or vim.api.nvim_buf_line_count(previewer.preview_bufnr) <= 1
  end, 20),
  "preview not cleared for no results"
)
query_to("partial")
wait_match("I found a partial lead.")
query_to("Review")
wait_match("Review the demo.")
assert(contents():find("Review complete.", 1, true))
assert(not contents():find("The demo is ready.", 1, true), "preview mixed sessions")
query_to("partial")
wait_match("I found a partial lead.")

-- Headless nvim stays in terminal-normal mode: verify the installed terminal
-- mappings, then invoke their real native actions, not simulated fzf scrolling.
local row = vim.api.nvim_win_get_cursor(win.preview_winid)[1]
local function topline()
  return vim.api.nvim_win_call(win.preview_winid, function()
    return vim.fn.line("w0")
  end)
end
local original_top = topline()
assert(vim.fn.maparg("<C-u>", "t"):find("half-page-up", 1, true))
win:preview_scroll("half-page-up")
assert(topline() < original_top, "Ctrl-U action did not scroll preview")
assert(vim.fn.maparg("<C-g>", "t"):find("reset", 1, true))
win:preview_scroll("reset")
assert(vim.api.nvim_win_get_cursor(win.preview_winid)[1] == row, "reset lost the match")
assert(vim.fn.maparg("<F2>", "t"):find("focus_preview", 1, true))
win:focus_preview()
assert(vim.api.nvim_get_current_win() == win.preview_winid)
vim.cmd("normal! gg")
assert(vim.api.nvim_win_get_cursor(0)[1] == 1)
vim.cmd("normal! G")
assert(vim.api.nvim_win_get_cursor(0)[1] == vim.api.nvim_buf_line_count(previewer.preview_bufnr))
vim.api.nvim_set_current_win(win.fzf_winid)
vim.api.nvim_chan_send(job, "\027")
assert(vim.wait(2000, function()
  return vim.api.nvim_get_current_buf() == source
end, 20))
print("Native fzf-lua full preview, session isolation, scroll, reset, focus and cancel passed")
vim.cmd("qa!")
