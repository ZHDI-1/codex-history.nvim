-- Metadata-first line results, complete previews, exact jumps and cancellation.
local root = vim.env.CODEX_HISTORY_ROOT or vim.fn.getcwd()
vim.opt.runtimepath:append(root)
local requests, pickers = {}, {}
vim.notify = function() end
vim.system = function(args, _, callback)
  table.insert(requests, { args = args, callback = callback })
  return {}
end
package.preload["fzf-lua"] = function()
  return {
    fzf_exec = function(entries, opts)
      table.insert(pickers, { entries = entries, opts = opts })
    end,
  }
end
local function drain()
  local done = false
  vim.schedule(function()
    done = true
  end)
  assert(vim.wait(1000, function()
    return done
  end, 1))
end
local function complete(data)
  data.protocol_version = 1
  requests[#requests].callback({ code = 0, stdout = vim.json.encode(data) })
  drain()
end
local function activate(text)
  for row, line in ipairs(vim.api.nvim_buf_get_lines(0, 0, -1, false)) do
    if line == text then
      vim.api.nvim_win_set_cursor(0, { row, 0 })
      vim.api.nvim_feedkeys(vim.keycode("<CR>"), "x", false)
      return
    end
  end
  error("missing item: " .. text)
end
local session = { id = "session-id", title = "Search demo", workspace = "/work/demo" }
local body = {}
for index = 0, 39 do
  body[#body + 1] = index == 18 and ""
    or index == 20 and (string.rep("long line ", 30) .. "needle 中文 \\path $(not-a-command)")
    or ("source line " .. index)
end
local events = {
  { kind = "user", label = "USER", text = "Previous question" },
  { kind = "answer", label = "FINAL ANSWER", text = table.concat(body, "\r\n") },
  { kind = "user", label = "USER", text = "Follow-up question" },
}
local history = require("codex_history")
local search = require("codex_history.search")
history.setup({ command = "synthetic-history", backend = "pi", open_cmd = "enew" })
history.open()
complete({
  backend = "pi",
  workspaces = { { name = "demo", path = "/work/demo", sessions = { session } } },
})
activate("demo")
activate("Search demo")
complete({ mode = "answers", session = session, events = events })
local buf = vim.api.nvim_get_current_buf()
local original_cursor = vim.api.nvim_win_get_cursor(0)
history.search()
local picker = pickers[#pickers]
assert(#picker.entries == 41, "results must be non-empty source lines, not whole messages")
assert(type(picker.opts.previewer) == "function", "must use a native buffer previewer")
assert(picker.opts.preview == nil, "transcript must not be embedded in a shell preview")
assert(picker.opts.fzf_opts["--nth"] == "1", "matching must use the transformed display field")
assert(picker.opts.keymap.builtin["<C-/>"] == "toggle-preview")
assert(picker.opts.keymap.builtin["<C-d>"] == "preview-half-page-down")
assert(picker.opts.keymap.builtin["<C-g>"] == "preview-reset")
assert(picker.opts.fzf_opts["--no-hscroll"], "metadata should stay visible while filtering")
assert(
  vim.deep_equal(vim.api.nvim_win_get_cursor(0), original_cursor),
  "opening search moved the transcript"
)
local function entry_with_needle(entries)
  for _, entry in ipairs(entries) do
    local fields = vim.split(entry, "\t", { plain = true })
    if fields[2]:find("needle", 1, true) then
      return entry, fields
    end
  end
  error("late line missing")
end
local selected, fields = entry_with_needle(picker.entries)
assert(fields[2]:find("M2:L21", 1, true))
assert(fields[2]:find("/work/demo", 1, true) < fields[2]:find("needle", 1, true))
assert(fields[2]:find("Search demo", 1, true) < fields[2]:find("needle", 1, true))
assert(#fields == 3, "fzf rows must not carry full transcripts")
assert(not fields[2]:find("source line 0", 1, true))
assert(fields[3] == fields[2], "hidden whole-message matches must not leak into results")
if vim.fn.executable("fzf") == 1 then
  for _, query in ipairs({ "needle", "Previous question" }) do
    local filtered = vim.fn.system({
      "fzf",
      "--delimiter=\t",
      "--with-nth=2",
      "--nth=" .. picker.opts.fzf_opts["--nth"],
      "--filter=" .. query,
    }, selected .. "\n")
    assert(
      (query == "needle") == (filtered ~= ""),
      "fzf must match visible lines, not hidden preview context"
    )
  end
end
picker.opts.fn_selected({ selected })
drain()
assert(
  vim.api.nvim_get_current_line():find("needle", 1, true),
  "scoped search did not jump to exact body line"
)

-- Global hits preserve the zero-based event protocol / one-based editor mapping.
history.search_all()
complete({
  backend = "pi",
  mode = "answers",
  candidates = {
    {
      backend = "pi",
      session_id = session.id,
      session_title = session.title,
      workspace = session.workspace,
      event_index = 0,
      kind = "user",
      text = events[1].text,
    },
    {
      backend = "pi",
      session_id = session.id,
      session_title = session.title,
      workspace = session.workspace,
      event_index = 2,
      kind = "user",
      text = events[3].text,
    },
    {
      backend = "pi",
      session_id = session.id,
      session_title = session.title,
      workspace = session.workspace,
      event_index = 1,
      kind = "answer",
      label = "FINAL ANSWER",
      text = events[2].text,
    },
  },
})
picker = pickers[#pickers]
selected = entry_with_needle(picker.entries)
picker.opts.fn_selected({ selected })
drain()
assert(vim.tbl_contains(requests[#requests].args, "transcript"))
complete({ mode = "answers", session = session, events = events })
assert(vim.api.nvim_get_current_line():find("needle", 1, true), "global search lost source line")

-- No fzf-lua: selecting a line previews first; cancel is non-destructive.
package.loaded["fzf-lua"] = {}
local choose, choices
vim.ui.select = function(items, _, callback)
  choices, choose = items, callback
end
history.search()
local choice
for _, item in ipairs(choices) do
  if item.display:find("needle", 1, true) then
    choice = item
  end
end
assert(choice.preview.lines == nil, "full preview should be built on demand")
local preview_lines, match_row = search.preview(choice)
local preview = table.concat(preview_lines, "\n")
for _, text in ipairs({
  "Previous question",
  "Follow-up question",
  "source line 0",
  "source line 39",
  "\\path $(not-a-command)",
}) do
  assert(preview:find(text, 1, true), "full preview lost: " .. text)
end
assert(preview_lines[match_row]:find("needle", 1, true))
assert(choice.preview == choices[1].preview, "line hits should share one session source")
assert(search.preview(choice) == preview_lines, "session preview should be cached")
local cursor = vim.api.nvim_win_get_cursor(0)
local count = #requests
choose(choice)
local preview_buf = vim.api.nvim_get_current_buf()
assert(preview_buf ~= buf)
assert(vim.bo[preview_buf].readonly and not vim.bo[preview_buf].modifiable)
assert(not vim.bo[preview_buf].modeline)
assert(vim.api.nvim_win_get_cursor(0)[1] == match_row)
assert(vim.wo.number)
vim.api.nvim_feedkeys("gg", "x", false)
assert(vim.api.nvim_win_get_cursor(0)[1] == 1, "preview cannot scroll before the match")
vim.api.nvim_feedkeys("G", "x", false)
assert(vim.api.nvim_win_get_cursor(0)[1] == #preview_lines, "preview cannot scroll after the match")
vim.api.nvim_feedkeys(vim.keycode("<Esc>"), "x", false)
assert(vim.api.nvim_get_current_buf() == buf)
assert(vim.deep_equal(vim.api.nvim_win_get_cursor(0), cursor))
assert(#requests == count)
choose(choice)
vim.api.nvim_feedkeys(vim.keycode("<CR>"), "x", false)
assert(vim.api.nvim_get_current_buf() == buf)
assert(vim.api.nvim_get_current_line():find("needle", 1, true))

-- An old fallback choice cannot open a preview after navigation invalidates it.
history.back()
choose(choice)
assert(vim.api.nvim_get_current_buf() == buf)
assert(#requests == count)
assert(search.plain("hello\27[2J\tworld\0") == "hello [2J world ")
assert(#search.hits({ text = "\n \r\n" }, false) == 0)
print("Neovim line search and context preview regression tests passed")
vim.cmd("qa!")
