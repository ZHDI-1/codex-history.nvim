local M = {}
local namespace = vim.api.nvim_create_namespace("codex-history-search-preview")

function M.plain(text)
  return (tostring(text or ""):gsub("%c", " "))
end

local function compact(text, limit)
  text = vim.trim(M.plain(text):gsub("%s+", " "))
  if vim.fn.strchars(text) > limit then
    return vim.fn.strcharpart(text, 0, limit - 1) .. "…"
  end
  return text
end

local function display_path(path)
  path = M.plain(path)
  local length = vim.fn.strchars(path)
  return length > 32 and ("…" .. vim.fn.strcharpart(path, length - 31)) or path
end

local function body_lines(text)
  local lines = vim.split(text or "", "\n", { plain = true })
  if lines[#lines] == "" then
    table.remove(lines)
  end
  for index, line in ipairs(lines) do
    lines[index] = M.plain(line:gsub("\r$", ""))
  end
  return lines
end

function M.hits(candidate)
  local hits = {}
  for index, line in ipairs(body_lines(candidate.text)) do
    if vim.trim(line) ~= "" then
      table.insert(hits, {
        line_index = index,
        display = string.format(
          "%s · %s · M%d:L%d │ %s",
          display_path(candidate.workspace),
          compact(candidate.session_title, 32),
          (candidate.event_index or 0) + 1,
          index,
          vim.trim(line)
        ),
      })
    end
  end
  return hits
end

-- One shared source per session, rendered lazily on first preview. Entries carry
-- only an opaque ID, never an encoded transcript or executable preview command.
function M.source(session, events)
  return { session = session, events = events }
end

function M.preview(choice)
  local source = choice.preview
  if not source.lines then
    local session = source.session
    source.lines = {
      M.plain(session.title),
      M.plain(session.workspace),
      M.plain(session.backend) .. " · " .. M.plain(session.id) .. " · " .. M.plain(
        session.started
      ),
      "",
    }
    source.body_starts, source.headers = {}, {}
    local indices = vim.tbl_keys(source.events)
    table.sort(indices)
    for _, index in ipairs(indices) do
      local event = source.events[index]
      local title = type(event.title) == "string" and (" · " .. M.plain(event.title)) or ""
      table.insert(
        source.lines,
        string.format(
          "## %s%s · message %d",
          M.plain(event.label or string.upper(event.kind or "event")),
          title,
          index
        )
      )
      table.insert(source.headers, #source.lines)
      source.body_starts[index] = #source.lines + 1
      vim.list_extend(source.lines, body_lines(event.text))
      table.insert(source.lines, "")
    end
  end
  local row = (source.body_starts[choice.target.event_index] or 1) + choice.target.line_index - 1
  return source.lines, row
end

local function preview_title(choice)
  return string.format(
    " %s · M%d:L%d ",
    compact(choice.preview.session.title, 40),
    choice.target.event_index,
    choice.target.line_index
  )
end

local function highlight(buf, choice, row)
  vim.api.nvim_buf_clear_namespace(buf, namespace, 0, -1)
  vim.api.nvim_buf_add_highlight(buf, namespace, "Title", 0, 0, -1)
  for _, header in ipairs(choice.preview.headers or {}) do
    vim.api.nvim_buf_add_highlight(buf, namespace, "Identifier", header - 1, 0, -1)
  end
  vim.api.nvim_buf_set_extmark(buf, namespace, row - 1, 0, {
    end_row = row,
    hl_group = "Search",
    hl_eol = true,
    sign_text = "›",
    sign_hl_group = "Search",
  })
end

local function fill_buffer(buf, lines)
  vim.bo[buf].modeline = false
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)
  vim.bo[buf].filetype = "markdown"
  vim.bo[buf].modifiable = false
  vim.bo[buf].readonly = true
end

-- Use fzf-lua's real Neovim buffer preview: line numbers, cursor centering,
-- scrollbar, preview focus and normal page/half-page navigation all work.
function M.previewer(picker)
  local Previewer = require("fzf-lua.previewer.builtin").base:extend()
  function Previewer:new(o, opts, win)
    self.super.new(self, o, opts, win)
    setmetatable(self, Previewer)
    return self
  end
  function Previewer:populate_preview_buf(entry)
    local choice = picker.by_id[entry:match("^([^\t]+)")]
    if not choice or not choice.preview then
      return false
    end
    local lines, row = M.preview(choice)
    local buf = self.preview_bufnr
    if
      self.source ~= choice.preview
      or buf ~= self.source_bufnr
      or not buf
      or not vim.api.nvim_buf_is_valid(buf)
    then
      buf = self:get_tmp_buffer()
      fill_buffer(buf, lines)
      self:set_preview_buf(buf)
      self.source = choice.preview
      self.source_bufnr = buf
    end
    highlight(buf, choice, row)
    self.orig_pos = { row, 0 }
    vim.api.nvim_win_set_cursor(self.win.preview_winid, self.orig_pos)
    vim.api.nvim_win_call(self.win.preview_winid, function()
      vim.cmd("normal! zz")
    end)
    self.win:update_preview_title(preview_title(choice))
    self.win:update_preview_scrollbar()
  end
  return Previewer
end

-- vim.ui.select has no focus-change hook. Its selection opens the same full,
-- scrollable transcript first; only Enter commits navigation to the match.
function M.show_preview(choice, on_open)
  local source_win = vim.api.nvim_get_current_win()
  local lines, row = M.preview(choice)
  local buf = vim.api.nvim_create_buf(false, true)
  vim.bo[buf].bufhidden = "wipe"
  fill_buffer(buf, lines)
  local width = math.max(1, math.min(110, vim.o.columns - 4))
  local height = math.max(1, math.min(#lines, vim.o.lines - 6))
  local win = vim.api.nvim_open_win(buf, true, {
    relative = "editor",
    style = "minimal",
    border = "rounded",
    width = width,
    height = height,
    row = math.max(0, math.floor((vim.o.lines - height - 2) / 2)),
    col = math.max(0, math.floor((vim.o.columns - width - 2) / 2)),
    title = preview_title(choice),
    footer = " Enter open match · Esc cancel · Ctrl-U/D scroll · g/G top/end ",
  })
  vim.wo[win].wrap = true
  vim.wo[win].number = true
  vim.wo[win].signcolumn = "yes"
  highlight(buf, choice, row)
  vim.api.nvim_win_set_cursor(win, { row, 0 })
  vim.api.nvim_win_call(win, function()
    vim.cmd("normal! zz")
  end)
  local function close()
    if vim.api.nvim_win_is_valid(win) then
      vim.api.nvim_win_close(win, true)
    end
    if vim.api.nvim_win_is_valid(source_win) then
      vim.api.nvim_set_current_win(source_win)
    end
  end
  for _, key in ipairs({ "<Esc>", "q" }) do
    vim.keymap.set("n", key, close, { buffer = buf, nowait = true })
  end
  vim.keymap.set("n", "<CR>", function()
    close()
    on_open(choice)
  end, { buffer = buf, nowait = true })
end

return M
