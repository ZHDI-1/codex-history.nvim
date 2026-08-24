local M = {}

local defaults = {
  command = "codex-history",
  codex_home = nil,
  export_dir = nil,
  active_only = false,
  open_cmd = "tabnew",
  mappings = true,
  fzf_lua_opts = {},
}

local config = vim.deepcopy(defaults)
local states = {}
local namespace = vim.api.nvim_create_namespace("codex-history")
local commands_registered = false

local function notify(message, level)
  vim.notify(message, level or vim.log.levels.INFO, { title = "Codex History" })
end

local function json_string(value)
  return type(value) == "string" and value or nil
end

local function set_highlights()
  local groups = {
    CodexHistoryTitle = { link = "Title" },
    CodexHistoryWorkspace = { link = "Directory" },
    CodexHistorySession = { link = "Function" },
    CodexHistoryMeta = { link = "Comment" },
    CodexHistoryUser = { link = "DiagnosticWarn" },
    CodexHistoryAnswer = { link = "DiagnosticOk" },
    CodexHistoryCommentary = { link = "DiagnosticInfo" },
    CodexHistoryReasoning = { link = "Special" },
    CodexHistoryTool = { link = "Identifier" },
    CodexHistorySystem = { link = "Comment" },
  }
  for name, definition in pairs(groups) do
    definition.default = true
    vim.api.nvim_set_hl(0, name, definition)
  end
end

local function state_for_current_buffer()
  return states[vim.api.nvim_get_current_buf()]
end

local function command_args(parts, export_override)
  local args = type(config.command) == "table" and vim.deepcopy(config.command)
    or { config.command }
  if config.codex_home and config.codex_home ~= "" then
    vim.list_extend(args, { "--codex-home", vim.fn.expand(config.codex_home) })
  end
  if config.active_only then
    table.insert(args, "--active-only")
  end
  local export_dir = export_override or config.export_dir
  if export_dir and export_dir ~= "" then
    vim.list_extend(args, { "--export-dir", vim.fn.expand(export_dir) })
  end
  vim.list_extend(args, parts)
  return args
end

local function replace_buffer(state, lines, line_items, highlights)
  if not vim.api.nvim_buf_is_valid(state.buf) then
    return
  end
  vim.bo[state.buf].readonly = false
  vim.bo[state.buf].modifiable = true
  vim.api.nvim_buf_set_lines(state.buf, 0, -1, false, #lines > 0 and lines or { "" })
  vim.api.nvim_buf_clear_namespace(state.buf, namespace, 0, -1)
  for _, highlight in ipairs(highlights or {}) do
    vim.api.nvim_buf_add_highlight(state.buf, namespace, highlight.group, highlight.line - 1, 0, -1)
  end
  state.line_items = line_items or {}
  vim.bo[state.buf].modifiable = false
  vim.bo[state.buf].readonly = true
end

local function set_view_filetype(state, filetype)
  if not vim.api.nvim_buf_is_valid(state.buf) then
    return
  end

  if filetype ~= "markdown" and vim.treesitter and vim.treesitter.stop then
    pcall(vim.treesitter.stop, state.buf)
  end
  if vim.bo[state.buf].filetype ~= filetype then
    vim.bo[state.buf].filetype = filetype
  end

  -- Setting the Markdown filetype lets parser managers install a missing
  -- parser. Starting it here also supports users who manage parsers manually.
  if filetype == "markdown" and vim.treesitter and vim.treesitter.start then
    pcall(vim.treesitter.start, state.buf, "markdown")
  end
end

local function render_loading(state, message)
  replace_buffer(state, {
    "CODEX HISTORY",
    "",
    message or "Loading…",
  }, {}, {
    { line = 1, group = "CodexHistoryTitle" },
    { line = 3, group = "CodexHistoryMeta" },
  })
end

local function request_json(state, args, on_success, opts)
  opts = opts or {}
  if not vim.api.nvim_buf_is_valid(state.buf) then
    return
  end

  local generation
  if opts.detached then
    generation = state.generation
  else
    state.generation = state.generation + 1
    generation = state.generation
    render_loading(state, opts.loading_message)
  end

  local ok, spawn_error = pcall(vim.system, args, { text = true }, function(result)
    vim.schedule(function()
      if not vim.api.nvim_buf_is_valid(state.buf) or generation ~= state.generation then
        return
      end
      if result.code ~= 0 then
        local detail = vim.trim(result.stderr or "")
        if detail == "" then
          detail = "backend exited with status " .. result.code
        end
        notify(detail, vim.log.levels.ERROR)
        if not opts.detached then
          replace_buffer(state, {
            "CODEX HISTORY",
            "",
            "Backend error",
            "",
            detail,
            "",
            "Press r to retry or q to close.",
          }, {}, {
            { line = 1, group = "CodexHistoryTitle" },
            { line = 3, group = "DiagnosticError" },
            { line = 7, group = "CodexHistoryMeta" },
          })
        end
        return
      end

      local decoded_ok, data = pcall(vim.json.decode, result.stdout or "")
      if not decoded_ok or type(data) ~= "table" then
        notify("Backend returned invalid JSON", vim.log.levels.ERROR)
        return
      end
      if data.protocol_version ~= 1 then
        notify(
          "Unsupported backend protocol version: " .. tostring(data.protocol_version),
          vim.log.levels.ERROR
        )
        return
      end
      on_success(data)
    end)
  end)
  if not ok then
    notify("Could not start backend: " .. tostring(spawn_error), vim.log.levels.ERROR)
  end
end

local function find_workspace(state)
  for _, workspace in ipairs((state.catalog and state.catalog.workspaces) or {}) do
    if workspace.path == state.workspace_path then
      return workspace
    end
  end
end

local function move_cursor_to_item(state, predicate)
  if vim.api.nvim_get_current_buf() ~= state.buf then
    return
  end
  for line, item in pairs(state.line_items) do
    if predicate(item) then
      pcall(vim.api.nvim_win_set_cursor, 0, { line, 0 })
      return
    end
  end
end

local function render_workspaces(state)
  state.view = "workspaces"
  set_view_filetype(state, "codex-history")
  local catalog = state.catalog or { workspaces = {}, warnings = {} }
  local session_count = 0
  for _, workspace in ipairs(catalog.workspaces or {}) do
    session_count = session_count + #(workspace.sessions or {})
  end

  local lines = {
    "CODEX HISTORY",
    "",
    string.format("%d workspaces · %d sessions", #(catalog.workspaces or {}), session_count),
    "",
  }
  local items = {}
  local highlights = {
    { line = 1, group = "CodexHistoryTitle" },
    { line = 3, group = "CodexHistoryMeta" },
  }
  for _, warning in ipairs(catalog.warnings or {}) do
    table.insert(lines, "Warning: " .. warning)
    table.insert(highlights, { line = #lines, group = "DiagnosticWarn" })
  end
  if #(catalog.warnings or {}) > 0 then
    table.insert(lines, "")
  end

  if #(catalog.workspaces or {}) == 0 then
    table.insert(lines, "No Codex sessions were found.")
    table.insert(lines, "")
    table.insert(lines, "Check require('codex_history').setup({ codex_home = '…' }).")
    table.insert(highlights, { line = #lines, group = "CodexHistoryMeta" })
  end

  for _, workspace in ipairs(catalog.workspaces or {}) do
    local item = { kind = "workspace", path = workspace.path }
    table.insert(lines, workspace.name)
    items[#lines] = item
    table.insert(highlights, { line = #lines, group = "CodexHistoryWorkspace" })
    table.insert(
      lines,
      string.format(
        "  %s  ·  %d sessions  ·  %d prompts  ·  updated %s",
        workspace.path,
        #(workspace.sessions or {}),
        workspace.prompt_count or 0,
        workspace.updated or "unknown"
      )
    )
    items[#lines] = item
    table.insert(highlights, { line = #lines, group = "CodexHistoryMeta" })
    table.insert(lines, "")
  end

  replace_buffer(state, lines, items, highlights)
  if state.workspace_path then
    move_cursor_to_item(state, function(item)
      return item.kind == "workspace" and item.path == state.workspace_path
    end)
  end
end

local function session_badge(session)
  if json_string(session.agent_path) then
    return "SUBAGENT"
  end
  if session.archived then
    return "ARCHIVED"
  end
  return "ACTIVE"
end

local function render_sessions(state)
  state.view = "sessions"
  set_view_filetype(state, "codex-history")
  local workspace = find_workspace(state)
  if not workspace then
    render_workspaces(state)
    notify("The selected workspace no longer exists", vim.log.levels.WARN)
    return
  end

  local lines = {
    "CODEX HISTORY  /  " .. workspace.name,
    "",
    workspace.path,
    string.format("%d sessions · Enter opens a read-only transcript", #(workspace.sessions or {})),
    "",
  }
  local items = {}
  local highlights = {
    { line = 1, group = "CodexHistoryTitle" },
    { line = 3, group = "CodexHistoryMeta" },
    { line = 4, group = "CodexHistoryMeta" },
  }
  for _, session in ipairs(workspace.sessions or {}) do
    local item = { kind = "session", id = session.id }
    table.insert(lines, session.title)
    items[#lines] = item
    table.insert(highlights, { line = #lines, group = "CodexHistorySession" })
    table.insert(
      lines,
      string.format(
        "  [%s] %s  ·  %d prompts  ·  %s  ·  %s",
        session_badge(session),
        session.started or "unknown",
        session.prompt_count or 0,
        session.source or "codex",
        session.id
      )
    )
    items[#lines] = item
    table.insert(highlights, { line = #lines, group = "CodexHistoryMeta" })
    table.insert(lines, "")
  end
  replace_buffer(state, lines, items, highlights)
  if state.session_id then
    move_cursor_to_item(state, function(item)
      return item.kind == "session" and item.id == state.session_id
    end)
  end
end

local transcript_highlights = {
  user = "CodexHistoryUser",
  answer = "CodexHistoryAnswer",
  commentary = "CodexHistoryCommentary",
  reasoning = "CodexHistoryReasoning",
  tool_call = "CodexHistoryTool",
  tool_result = "CodexHistoryTool",
  developer = "CodexHistorySystem",
  system = "CodexHistorySystem",
}

local function transcript_summary(data)
  local diagnostics = data.diagnostics or {}
  local parts = {
    string.format("%d human turn(s)", data.turn_count or 0),
    string.format("%d final answer(s)", data.answer_count or 0),
  }
  local exceptional = {
    { diagnostics.aborted_turns, "aborted" },
    { diagnostics.rolled_back_turns, "rolled back" },
    { diagnostics.compacted_windows, "compacted window(s)" },
    { diagnostics.duplicate_indexed_prompts, "duplicate index prompt(s) ignored" },
    { diagnostics.recovered_indexed_prompts, "prompt(s) recovered from history.jsonl" },
  }
  for _, item in ipairs(exceptional) do
    if (item[1] or 0) > 0 then
      table.insert(parts, string.format("%d %s", item[1], item[2]))
    end
  end
  return table.concat(parts, " · ")
end

local function render_transcript(state)
  state.view = "transcript"
  local data = state.transcript
  if not data then
    return
  end
  local session = data.session
  local mode_label = data.mode == "full" and "FULL TRANSCRIPT" or "HUMAN TURNS + ANSWERS / STATUS"
  local lines = {
    "CODEX HISTORY  /  " .. session.title,
    "",
    string.format("%s  ·  %s", mode_label, session.started or "unknown"),
    session.workspace .. "  ·  " .. session.id,
    transcript_summary(data),
    "",
  }
  local highlights = {
    { line = 1, group = "CodexHistoryTitle" },
    { line = 3, group = "CodexHistoryMeta" },
    { line = 4, group = "CodexHistoryMeta" },
    { line = 5, group = "CodexHistoryMeta" },
  }
  local items = {}

  for event_index, event in ipairs(data.events or {}) do
    table.insert(
      lines,
      "────────────────────────────────────────────────────────────────────────"
    )
    table.insert(highlights, { line = #lines, group = "CodexHistoryMeta" })
    local timestamp = json_string(event.timestamp) or ""
    local time = timestamp:match("T(%d%d:%d%d)")
    local header = (time and (time .. "  ") or "")
      .. (event.label or string.upper(event.kind or "event"))
    local event_title = json_string(event.title)
    if event_title and event_title ~= "" then
      header = header .. "  ·  " .. event_title
    end
    table.insert(lines, header)
    items[#lines] = { kind = "event", event_index = event_index }
    table.insert(highlights, {
      line = #lines,
      group = transcript_highlights[event.kind] or "CodexHistoryMeta",
    })
    table.insert(lines, "")
    local body = vim.split(event.text or "", "\n", { plain = true })
    if #body == 0 then
      body = { "(empty)" }
    end
    for _, line in ipairs(body) do
      table.insert(lines, "  " .. line)
    end
    table.insert(lines, "")
  end
  if #(data.events or {}) == 0 then
    table.insert(lines, "No displayable transcript events were found.")
  end
  if (data.malformed_lines or 0) > 0 then
    table.insert(lines, "")
    table.insert(lines, string.format("%d malformed record(s) were skipped.", data.malformed_lines))
    table.insert(highlights, { line = #lines, group = "DiagnosticWarn" })
  end
  replace_buffer(state, lines, items, highlights)
  set_view_filetype(state, "markdown")
  if state.pending_event_index then
    local event_index = state.pending_event_index
    state.pending_event_index = nil
    move_cursor_to_item(state, function(item)
      return item.kind == "event" and item.event_index == event_index
    end)
  else
    pcall(vim.api.nvim_win_set_cursor, 0, { 1, 0 })
  end
end

local function load_catalog(state, preserve_view)
  request_json(state, command_args({ "catalog" }), function(data)
    state.catalog = data
    if preserve_view == "sessions" and state.workspace_path then
      render_sessions(state)
    else
      render_workspaces(state)
    end
  end, { loading_message = "Loading Codex workspaces…" })
end

local function load_transcript(state)
  if not state.session_id then
    return
  end
  request_json(
    state,
    command_args({
      "transcript",
      state.session_id,
      "--mode",
      state.mode,
    }),
    function(data)
      state.transcript = data
      render_transcript(state)
    end,
    { loading_message = "Parsing session transcript…" }
  )
end

local function open_item(state, item)
  if not item then
    return
  end
  if item.kind == "workspace" then
    state.workspace_path = item.path
    state.session_id = nil
    render_sessions(state)
  elseif item.kind == "session" then
    state.session_id = item.id
    state.mode = state.mode or "answers"
    load_transcript(state)
  end
end

local function activate(state)
  local cursor = vim.api.nvim_win_get_cursor(0)[1]
  open_item(state, state.line_items[cursor])
end

local function go_back(state)
  if state.view == "transcript" then
    state.transcript = nil
    render_sessions(state)
  elseif state.view == "sessions" then
    render_workspaces(state)
  else
    pcall(vim.api.nvim_buf_delete, state.buf, { force = true })
  end
end

local function refresh(state)
  if state.view == "transcript" then
    load_transcript(state)
  elseif state.view == "sessions" then
    load_catalog(state, "sessions")
  else
    load_catalog(state, "workspaces")
  end
end

local function set_mode(state, mode)
  if state.view ~= "transcript" then
    notify("Open a session transcript first", vim.log.levels.WARN)
    return
  end
  if state.mode == mode and state.transcript then
    return
  end
  state.mode = mode
  load_transcript(state)
end

local function toggle_mode(state)
  set_mode(state, state.mode == "full" and "answers" or "full")
end

local function export_current(state, directory)
  if state.view ~= "transcript" or not state.session_id then
    notify("Open a session transcript first", vim.log.levels.WARN)
    return
  end
  request_json(state, command_args({ "export", state.session_id }, directory), function(data)
    notify("Exported " .. data.path)
  end, { detached = true })
end

local function picker_text(value, max_chars)
  local text = vim.trim(tostring(value or ""):gsub("%s+", " "))
  if max_chars and vim.fn.strchars(text) > max_chars then
    return vim.fn.strcharpart(text, 0, math.max(0, max_chars - 1)) .. "…"
  end
  return text
end

local function picker_add(picker, display, search_text, target)
  local id = tostring(#picker.choices + 1)
  local choice = {
    id = id,
    display = picker_text(display),
    target = target,
  }
  picker.choices[#picker.choices + 1] = choice
  picker.by_id[id] = choice
  picker.entries[#picker.entries + 1] = table.concat({
    id,
    choice.display,
    picker_text(search_text),
  }, "\t")
end

local function scoped_picker(state)
  local picker = {
    prompt = "Codex History",
    entries = {},
    choices = {},
    by_id = {},
  }
  if state.view == "workspaces" then
    picker.prompt = "Codex workspaces"
    for _, workspace in ipairs((state.catalog and state.catalog.workspaces) or {}) do
      local display = string.format(
        "%s · %s · %d sessions",
        workspace.name,
        workspace.path,
        #(workspace.sessions or {})
      )
      picker_add(picker, display, display, { kind = "workspace", path = workspace.path })
    end
  elseif state.view == "sessions" then
    picker.prompt = "Codex sessions"
    local workspace = find_workspace(state)
    for _, session in ipairs((workspace and workspace.sessions) or {}) do
      local display = string.format(
        "%s · %s · %s · %s",
        session.title,
        session.started or "unknown",
        session.source or "codex",
        session.id
      )
      picker_add(picker, display, display, { kind = "session", id = session.id })
    end
  elseif state.view == "transcript" then
    picker.prompt = state.mode == "full" and "Codex full transcript" or "Codex clean turns"
    for event_index, event in ipairs((state.transcript and state.transcript.events) or {}) do
      local event_title = json_string(event.title)
      local display = string.format(
        "%s%s · %s",
        event.label or string.upper(event.kind or "event"),
        event_title and (" · " .. event_title) or "",
        picker_text(event.text, 160)
      )
      picker_add(
        picker,
        display,
        table.concat({ event.label or "", event_title or "", event.text or "" }, " "),
        { kind = "event", event_index = event_index }
      )
    end
  end
  return picker
end

local function global_picker(data)
  local picker = {
    prompt = data.mode == "full" and "All Codex sessions · full" or "All Codex sessions · clean",
    entries = {},
    choices = {},
    by_id = {},
  }
  for _, candidate in ipairs(data.candidates or {}) do
    local event_title = json_string(candidate.title)
    local display = string.format(
      "%s · %s · %s%s · %s",
      candidate.workspace,
      candidate.session_title,
      candidate.label or string.upper(candidate.kind or "event"),
      event_title and (" · " .. event_title) or "",
      picker_text(candidate.text, 160)
    )
    picker_add(
      picker,
      display,
      table.concat({
        candidate.workspace or "",
        candidate.session_title or "",
        candidate.session_id or "",
        candidate.started or "",
        candidate.label or "",
        event_title or "",
        candidate.text or "",
      }, " "),
      {
        kind = "global_event",
        session_id = candidate.session_id,
        workspace = candidate.workspace,
        event_index = (candidate.event_index or 0) + 1,
      }
    )
  end
  return picker
end

local function apply_picker_target(state, target)
  if target.kind == "event" then
    move_cursor_to_item(state, function(item)
      return item.kind == "event" and item.event_index == target.event_index
    end)
  elseif target.kind == "global_event" then
    state.workspace_path = target.workspace
    state.session_id = target.session_id
    state.pending_event_index = target.event_index
    state.mode = state.mode or "answers"
    load_transcript(state)
  else
    open_item(state, target)
  end
end

local function run_fuzzy_picker(state, picker)
  if #picker.choices == 0 then
    notify("No candidates in the current search scope", vim.log.levels.WARN)
    return
  end

  local ok, fzf_lua = pcall(require, "fzf-lua")
  if ok and type(fzf_lua.fzf_exec) == "function" then
    local opts = vim.tbl_deep_extend("force", {
      prompt = picker.prompt .. "> ",
      previewer = false,
      fzf_opts = {
        ["--no-multi"] = true,
        ["--delimiter"] = "[\t]",
        ["--with-nth"] = "2",
      },
      winopts = { title = " " .. picker.prompt .. " " },
    }, config.fzf_lua_opts or {})
    opts.fn_selected = function(selected)
      local id = selected and selected[1] and selected[1]:match("^([^\t]+)")
      local choice = id and picker.by_id[id]
      if choice then
        vim.schedule(function()
          apply_picker_target(state, choice.target)
        end)
      end
    end
    fzf_lua.fzf_exec(picker.entries, opts)
    return
  end

  vim.ui.select(picker.choices, {
    prompt = picker.prompt,
    format_item = function(choice)
      return choice.display
    end,
  }, function(choice)
    if choice then
      apply_picker_target(state, choice.target)
    end
  end)
end

local function fuzzy_search(state, global)
  if not global then
    run_fuzzy_picker(state, scoped_picker(state))
    return
  end
  notify("Building global Codex history search…")
  request_json(
    state,
    command_args({ "search", "--mode", state.mode or "answers" }),
    function(data)
      if #(data.warnings or {}) > 0 then
        notify(
          string.format("Global search skipped %d unreadable session(s)", #data.warnings),
          vim.log.levels.WARN
        )
      end
      run_fuzzy_picker(state, global_picker(data))
    end,
    { detached = true }
  )
end

local function show_help()
  local lines = {
    "Codex History",
    "",
    "<CR>, <leader>co  Open workspace/session",
    "<BS>, <leader>cb  Go back",
    "q                 Close browser",
    "<leader>cr        Refresh current view",
    "<leader>ct        Toggle full / clean transcript",
    "<leader>ce        Export human turns",
    "<leader>cs        Fzf search current scope",
    "<leader>cS        Fzf search all sessions",
    "/, n, N           Native Neovim search / next / previous",
    "?                 This help",
    "",
    "Commands: :CodexHistoryFull, :CodexHistoryAnswers,",
    "          :CodexHistoryToggle, :CodexHistoryExport",
    "          :CodexHistorySearch, :CodexHistorySearchAll",
    "",
    "Press q to close",
  }
  local width = math.max(20, math.min(64, vim.o.columns - 4))
  local height = math.max(4, math.min(#lines, vim.o.lines - 4))
  local row = math.max(0, math.floor((vim.o.lines - height) / 2))
  local col = math.max(0, math.floor((vim.o.columns - width) / 2))
  local buf = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)
  vim.bo[buf].modifiable = false
  local win = vim.api.nvim_open_win(buf, true, {
    relative = "editor",
    row = row,
    col = col,
    width = width,
    height = height,
    style = "minimal",
    border = "rounded",
    title = " Help ",
    title_pos = "center",
  })
  local close = function()
    if vim.api.nvim_win_is_valid(win) then
      vim.api.nvim_win_close(win, true)
    end
  end
  vim.keymap.set("n", "q", close, { buffer = buf, silent = true })
end

local function install_mappings(state)
  if not config.mappings then
    return
  end
  local opts = function(description)
    return {
      buffer = state.buf,
      silent = true,
      nowait = true,
      desc = "Codex History: " .. description,
    }
  end
  vim.keymap.set("n", "<CR>", function()
    activate(state)
  end, opts("open"))
  vim.keymap.set("n", "<leader>co", function()
    activate(state)
  end, opts("open"))
  vim.keymap.set("n", "<BS>", function()
    go_back(state)
  end, opts("back"))
  vim.keymap.set("n", "<leader>cb", function()
    go_back(state)
  end, opts("back"))
  vim.keymap.set("n", "q", function()
    pcall(vim.api.nvim_buf_delete, state.buf, { force = true })
  end, opts("close"))
  vim.keymap.set("n", "<leader>cr", function()
    refresh(state)
  end, opts("refresh"))
  vim.keymap.set("n", "<leader>ct", function()
    toggle_mode(state)
  end, opts("toggle transcript mode"))
  vim.keymap.set("n", "<leader>ce", function()
    export_current(state)
  end, opts("export answers"))
  vim.keymap.set("n", "<leader>cs", function()
    fuzzy_search(state, false)
  end, opts("fuzzy search current scope"))
  vim.keymap.set("n", "<leader>cS", function()
    fuzzy_search(state, true)
  end, opts("fuzzy search all sessions"))
  vim.keymap.set("n", "?", show_help, opts("help"))
end

function M.open()
  set_highlights()
  vim.cmd(config.open_cmd)
  local buf = vim.api.nvim_get_current_buf()
  pcall(vim.api.nvim_buf_set_name, buf, "codex-history://browser/" .. buf)
  vim.bo[buf].buftype = "nofile"
  vim.bo[buf].bufhidden = "wipe"
  vim.bo[buf].swapfile = false
  vim.bo[buf].undofile = false
  vim.bo[buf].filetype = "codex-history"
  vim.wo.wrap = true
  vim.wo.linebreak = true
  vim.wo.breakindent = true
  vim.wo.number = false
  vim.wo.relativenumber = false

  local state = {
    buf = buf,
    view = "workspaces",
    mode = "answers",
    generation = 0,
    line_items = {},
  }
  states[buf] = state
  vim.api.nvim_create_autocmd("BufWipeout", {
    buffer = buf,
    once = true,
    callback = function()
      states[buf] = nil
    end,
  })
  install_mappings(state)
  load_catalog(state, "workspaces")
end

function M.refresh()
  local state = state_for_current_buffer()
  if state then
    refresh(state)
  else
    notify("Not in a Codex History buffer", vim.log.levels.WARN)
  end
end

function M.back()
  local state = state_for_current_buffer()
  if state then
    go_back(state)
  else
    notify("Not in a Codex History buffer", vim.log.levels.WARN)
  end
end

function M.full()
  local state = state_for_current_buffer()
  if state then
    set_mode(state, "full")
  else
    notify("Not in a Codex History buffer", vim.log.levels.WARN)
  end
end

function M.answers()
  local state = state_for_current_buffer()
  if state then
    set_mode(state, "answers")
  else
    notify("Not in a Codex History buffer", vim.log.levels.WARN)
  end
end

function M.toggle()
  local state = state_for_current_buffer()
  if state then
    toggle_mode(state)
  else
    notify("Not in a Codex History buffer", vim.log.levels.WARN)
  end
end

function M.export(directory)
  local state = state_for_current_buffer()
  if state then
    export_current(state, directory)
  else
    notify("Not in a Codex History buffer", vim.log.levels.WARN)
  end
end

function M.search()
  local state = state_for_current_buffer()
  if state then
    fuzzy_search(state, false)
  else
    notify("Not in a Codex History buffer", vim.log.levels.WARN)
  end
end

function M.search_all()
  local state = state_for_current_buffer()
  if state then
    fuzzy_search(state, true)
  else
    notify("Not in a Codex History buffer", vim.log.levels.WARN)
  end
end

function M._register_commands()
  if commands_registered then
    return
  end
  commands_registered = true
  vim.api.nvim_create_user_command("CodexHistory", M.open, { desc = "Browse local Codex history" })
  vim.api.nvim_create_user_command(
    "CodexHistoryRefresh",
    M.refresh,
    { desc = "Refresh Codex History" }
  )
  vim.api.nvim_create_user_command(
    "CodexHistoryBack",
    M.back,
    { desc = "Go back in Codex History" }
  )
  vim.api.nvim_create_user_command(
    "CodexHistoryFull",
    M.full,
    { desc = "Show the full transcript" }
  )
  vim.api.nvim_create_user_command(
    "CodexHistoryAnswers",
    M.answers,
    { desc = "Show reconstructed human turns" }
  )
  vim.api.nvim_create_user_command(
    "CodexHistoryToggle",
    M.toggle,
    { desc = "Toggle transcript mode" }
  )
  vim.api.nvim_create_user_command("CodexHistoryExport", function(args)
    M.export(args.args ~= "" and args.args or nil)
  end, {
    nargs = "?",
    complete = "dir",
    desc = "Export reconstructed human turns to Markdown",
  })
  vim.api.nvim_create_user_command(
    "CodexHistorySearch",
    M.search,
    { desc = "Fuzzy search the current Codex History scope" }
  )
  vim.api.nvim_create_user_command(
    "CodexHistorySearchAll",
    M.search_all,
    { desc = "Fuzzy search all Codex History sessions" }
  )
end

function M.setup(opts)
  config = vim.tbl_deep_extend("force", vim.deepcopy(defaults), opts or {})
  M._register_commands()
end

return M
