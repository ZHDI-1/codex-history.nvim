local M = {}

local roles = {
  "foreground",
  "background",
  "muted",
  "border",
  "selection_bg",
  "selection_fg",
  "accent",
  "accent_fg",
  "search_bg",
  "search_fg",
  "user",
  "answer",
  "commentary",
  "reasoning",
  "tool_call",
  "tool_result",
  "system",
  "error",
}

local role_set = {}
for _, role in ipairs(roles) do
  role_set[role] = true
end

local builtin = {
  dark = {
    foreground = "#ebdbb2",
    background = "#282828",
    muted = "#928374",
    border = "#504945",
    selection_bg = "#504945",
    selection_fg = "#ebdbb2",
    accent = "#fabd2f",
    accent_fg = "#282828",
    search_bg = "#fe8019",
    search_fg = "#282828",
    user = "#fabd2f",
    answer = "#b8bb26",
    commentary = "#83a598",
    reasoning = "#d3869b",
    tool_call = "#8ec07c",
    tool_result = "#ebdbb2",
    system = "#928374",
    error = "#fb4934",
  },
  light = {
    foreground = "#3c3836",
    background = "#fbf1c7",
    muted = "#7c6f64",
    border = "#d5c4a1",
    selection_bg = "#d5c4a1",
    selection_fg = "#3c3836",
    accent = "#076678",
    accent_fg = "#fbf1c7",
    search_bg = "#af3a03",
    search_fg = "#fbf1c7",
    user = "#af3a03",
    answer = "#79740e",
    commentary = "#076678",
    reasoning = "#8f3f71",
    tool_call = "#427b58",
    tool_result = "#3c3836",
    system = "#7c6f64",
    error = "#9d0006",
  },
}

local owned_windows = {}

local function validate_overrides(overrides)
  if overrides == nil then
    return { common = {}, dark = {}, light = {} }
  end
  if type(overrides) ~= "table" then
    error("codex-history palette must be a table with common, dark, and/or light tables")
  end
  for section, values in pairs(overrides) do
    if section ~= "common" and section ~= "dark" and section ~= "light" then
      error("codex-history palette has unknown section `" .. tostring(section) .. "`")
    end
    if type(values) ~= "table" then
      error("codex-history palette." .. section .. " must be a table")
    end
    for role, value in pairs(values) do
      if not role_set[role] then
        error("codex-history palette." .. section .. " has unknown role `" .. tostring(role) .. "`")
      end
      if type(value) ~= "string" or not value:match("^#%x%x%x%x%x%x$") then
        error("codex-history palette." .. section .. "." .. role .. " must be exactly #RRGGBB")
      end
    end
  end
  return vim.tbl_deep_extend("force", { common = {}, dark = {}, light = {} }, overrides)
end

function M.normalize(config)
  local mode = config.theme
  if mode == nil then
    mode = "auto"
  end
  if mode ~= false and mode ~= "auto" and mode ~= "dark" and mode ~= "light" then
    error("codex-history theme must be false, `auto`, `dark`, or `light`")
  end
  return {
    enabled = mode ~= false,
    mode = mode,
    overrides = validate_overrides(config.palette),
  }
end

local function variant(options)
  if options.mode == "dark" or options.mode == "light" then
    return options.mode
  end
  return vim.o.background == "light" and "light" or "dark"
end

local function resolved_palette(options)
  local selected = variant(options)
  return vim.tbl_deep_extend(
    "force",
    vim.deepcopy(builtin[selected]),
    options.overrides.common,
    options.overrides[selected]
  ),
    selected
end

local function define(namespace, name, value)
  vim.api.nvim_set_hl(namespace, name, value)
end

local function define_editor_links(namespace)
  local links = {
    CodexHistoryTitle = "Title",
    CodexHistoryWorkspace = "Directory",
    CodexHistorySession = "Function",
    CodexHistoryMeta = "Comment",
    CodexHistoryUser = "DiagnosticWarn",
    CodexHistoryAnswer = "DiagnosticOk",
    CodexHistoryCommentary = "DiagnosticInfo",
    CodexHistoryReasoning = "Special",
    CodexHistoryToolCall = "Identifier",
    CodexHistoryToolResult = "Identifier",
    CodexHistorySystem = "Comment",
    CodexHistoryError = "DiagnosticError",
    CodexHistoryWarning = "DiagnosticWarn",
  }
  for name, link in pairs(links) do
    define(namespace, name, { link = link })
  end
end

local function define_theme(state)
  local namespace = state.theme_namespace
  if not state.theme_options.enabled then
    define_editor_links(namespace)
    state.theme_variant = false
    return
  end

  local palette, selected = resolved_palette(state.theme_options)
  state.theme_variant = selected
  state.theme_palette = palette
  local base = { fg = palette.foreground, bg = palette.background }
  for _, name in ipairs({ "Normal", "NormalNC", "EndOfBuffer", "SignColumn" }) do
    define(namespace, name, base)
  end
  define(namespace, "NormalFloat", base)
  define(namespace, "FloatBorder", { fg = palette.border, bg = palette.background })
  define(namespace, "WinSeparator", { fg = palette.border, bg = palette.background })
  define(namespace, "Visual", { fg = palette.selection_fg, bg = palette.selection_bg })
  define(namespace, "CursorLine", { fg = palette.selection_fg, bg = palette.selection_bg })
  define(namespace, "Search", { fg = palette.search_fg, bg = palette.search_bg })
  define(namespace, "IncSearch", { fg = palette.search_fg, bg = palette.search_bg, bold = true })
  define(namespace, "CurSearch", { fg = palette.search_fg, bg = palette.search_bg, bold = true })
  define(namespace, "CodexHistoryTitle", {
    fg = palette.accent_fg,
    bg = palette.accent,
    bold = true,
  })
  define(namespace, "CodexHistoryWorkspace", { fg = palette.tool_call, bold = true })
  define(namespace, "CodexHistorySession", { fg = palette.commentary, bold = true })
  define(namespace, "CodexHistoryMeta", { fg = palette.muted })
  define(namespace, "CodexHistoryUser", { fg = palette.user, bold = true })
  define(namespace, "CodexHistoryAnswer", { fg = palette.answer, bold = true })
  define(namespace, "CodexHistoryCommentary", { fg = palette.commentary, bold = true })
  define(namespace, "CodexHistoryReasoning", { fg = palette.reasoning, italic = true })
  define(namespace, "CodexHistoryToolCall", { fg = palette.tool_call })
  define(namespace, "CodexHistoryToolResult", { fg = palette.tool_result })
  define(namespace, "CodexHistorySystem", { fg = palette.system })
  define(namespace, "CodexHistoryError", { fg = palette.error, bold = true })
  define(namespace, "CodexHistoryWarning", { fg = palette.user, bold = true })
end

local function current_namespace(win)
  local ok, namespace = pcall(vim.api.nvim_get_hl_ns, { winid = win })
  return ok and namespace or -1
end

function M.apply_window(state, win, expected_buf)
  if not state or not vim.api.nvim_win_is_valid(win) then
    return
  end
  expected_buf = expected_buf or state.buf
  if vim.api.nvim_win_get_buf(win) ~= expected_buf then
    return
  end
  local owned = owned_windows[win]
  if not owned or owned.namespace ~= state.theme_namespace or owned.buf ~= expected_buf then
    if owned and current_namespace(win) == owned.namespace then
      vim.api.nvim_win_set_hl_ns(win, owned.previous)
    end
    owned_windows[win] = {
      namespace = state.theme_namespace,
      previous = current_namespace(win),
      buf = expected_buf,
    }
  end
  vim.api.nvim_win_set_hl_ns(win, state.theme_namespace)
end

function M.apply(state)
  for _, win in ipairs(vim.fn.win_findbuf(state.buf)) do
    M.apply_window(state, win)
  end
end

function M.restore_window(win)
  local owned = owned_windows[win]
  if not owned then
    return
  end
  if vim.api.nvim_win_is_valid(win) then
    if current_namespace(win) == owned.namespace then
      vim.api.nvim_win_set_hl_ns(win, owned.previous)
    end
  end
  owned_windows[win] = nil
end

function M.sync()
  local stale = {}
  for win, owned in pairs(owned_windows) do
    if not vim.api.nvim_win_is_valid(win) or vim.api.nvim_win_get_buf(win) ~= owned.buf then
      table.insert(stale, win)
    end
  end
  for _, win in ipairs(stale) do
    M.restore_window(win)
  end
end

function M.attach(state)
  state.theme_options = M.normalize(state.request_config)
  state.theme_namespace = vim.api.nvim_create_namespace("")
  define_theme(state)
  M.apply(state)
end

function M.refresh(state, background_changed)
  if not state or not state.theme_namespace then
    return
  end
  if background_changed and state.theme_options.mode ~= "auto" then
    return
  end
  define_theme(state)
  M.apply(state)
end

function M.detach(state)
  if not state or not state.theme_namespace then
    return
  end
  local windows = {}
  for win, owned in pairs(owned_windows) do
    if owned.namespace == state.theme_namespace then
      table.insert(windows, win)
    end
  end
  for _, win in ipairs(windows) do
    M.restore_window(win)
  end
end

return M
