local root = vim.env.CODEX_HISTORY_ROOT or vim.fn.getcwd()
local command = vim.env.CODEX_HISTORY_BACKEND or (root .. "/target/debug/codex-history")
local codex_fixture = root .. "/tests/fixtures/codex-home"

assert(vim.fn.executable(command) == 1, "build the codex-history binary before this test")
vim.opt.runtimepath:append(root)
local history = require("codex_history")

local function namespace(win)
  return vim.api.nvim_get_hl_ns({ winid = win })
end

local function color(ns, group, key)
  return vim.api.nvim_get_hl(ns, { name = group })[key]
end

local function assert_color(ns, group, key, expected)
  assert(
    color(ns, group, key) == tonumber(expected:sub(2), 16),
    string.format("%s.%s was not %s", group, key, expected)
  )
end

local function setup(opts)
  opts = vim.tbl_deep_extend("force", {
    command = command,
    backend = "codex",
    codex_home = codex_fixture,
    open_cmd = "tabnew",
  }, opts or {})
  history.setup(opts)
end

-- Auto follows 'background' without touching global editor highlights.
vim.api.nvim_set_hl(0, "Normal", { fg = "#123456", bg = "#654321" })
vim.o.background = "dark"
local global_normal = vim.api.nvim_get_hl(0, { name = "Normal" })
setup({ theme = "auto" })
vim.cmd("CodexHistory")
local auto_win = vim.api.nvim_get_current_win()
local auto_ns = namespace(auto_win)
assert(auto_ns > 0, "browser did not activate a window-local highlight namespace")
assert_color(auto_ns, "Normal", "bg", "#282828")
assert(vim.deep_equal(vim.api.nvim_get_hl(0, { name = "Normal" }), global_normal))
vim.api.nvim_feedkeys("?", "x", false)
local help_win = vim.api.nvim_get_current_win()
assert(
  help_win ~= auto_win and namespace(help_win) == auto_ns,
  "help popup did not use browser theme"
)
vim.api.nvim_feedkeys("q", "x", false)
assert(vim.api.nvim_get_current_win() == auto_win, "help popup did not close")

vim.o.background = "light"
assert_color(auto_ns, "Normal", "bg", "#fbf1c7")
assert_color(auto_ns, "Search", "bg", "#af3a03")
vim.cmd("colorscheme default")
local expected_auto = vim.o.background == "light" and "#fbf1c7" or "#282828"
assert_color(auto_ns, "Normal", "bg", expected_auto)

-- Forced variants ignore background changes and each browser snapshots config.
setup({ theme = "dark" })
vim.cmd("CodexHistory")
local dark_win = vim.api.nvim_get_current_win()
local dark_ns = namespace(dark_win)
vim.o.background = "light"
assert_color(dark_ns, "Normal", "bg", "#282828")

setup({
  theme = "light",
  palette = {
    common = { accent = "#112233" },
    light = { background = "#abcdef", search_bg = "#445566" },
  },
})
vim.cmd("CodexHistory")
local light_buf = vim.api.nvim_get_current_buf()
local light_win = vim.api.nvim_get_current_win()
local light_ns = namespace(light_win)
assert(light_ns ~= dark_ns, "concurrent browser themes shared a namespace")
assert_color(light_ns, "Normal", "bg", "#abcdef")
assert_color(light_ns, "CodexHistoryTitle", "bg", "#112233")
assert_color(light_ns, "Search", "bg", "#445566")
assert_color(dark_ns, "Normal", "bg", "#282828")

-- A browser buffer shown in another split receives the same namespace.
vim.cmd("vsplit")
local split_win = vim.api.nvim_get_current_win()
vim.api.nvim_win_set_buf(split_win, light_buf)
assert(namespace(split_win) == light_ns, "browser theme was not applied in a new split")
vim.api.nvim_win_close(split_win, true)

-- Leaving the browser restores the window's pre-browser namespace and does not
-- leak Gruvbox Normal into an ordinary buffer.
vim.api.nvim_set_current_win(light_win)
local ordinary = vim.api.nvim_create_buf(true, false)
vim.api.nvim_win_set_buf(light_win, ordinary)
assert(namespace(light_win) == -1, "browser namespace leaked into an ordinary window")
assert(color(0, "Normal", "bg") ~= tonumber("abcdef", 16), "global Normal was overwritten")

-- Restoration preserves a non-default namespace owned by another UI.
local prior_ns = vim.api.nvim_create_namespace("")
vim.api.nvim_set_hl(prior_ns, "Normal", { fg = "#010203", bg = "#040506" })
vim.api.nvim_win_set_hl_ns(light_win, prior_ns)
setup({ theme = "dark", open_cmd = "enew" })
vim.cmd("CodexHistory")
assert(namespace(light_win) ~= prior_ns)
local replacement = vim.api.nvim_create_buf(true, false)
vim.api.nvim_win_set_buf(light_win, replacement)
assert(namespace(light_win) == prior_ns, "previous window namespace was not restored")

-- theme=false retains editor styling while keeping buffer-local semantic links.
setup({ theme = false })
vim.cmd("CodexHistory")
local plain_ns = namespace(vim.api.nvim_get_current_win())
assert(vim.api.nvim_get_hl(plain_ns, { name = "Normal" }).bg == nil)
assert(vim.api.nvim_get_hl(plain_ns, { name = "CodexHistoryTitle", link = true }).link == "Title")

assert(
  vim.api.nvim_get_hl(plain_ns, { name = "CodexHistoryWarning", link = true }).link
    == "DiagnosticWarn"
)

-- Plugin warnings stay readable in a forced opposite variant, regardless of
-- the editor's global diagnostic color. Check actual catalog/transcript marks.
local function wait_contains(needle)
  assert(
    vim.wait(5000, function()
      return table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, false), "\n"):find(needle, 1, true)
        ~= nil
    end, 20),
    "missing warning text: " .. needle
  )
end
local function warning_mark(needle)
  wait_contains(needle)
  local rows = vim.api.nvim_buf_get_lines(0, 0, -1, false)
  local marks = vim.api.nvim_buf_get_extmarks(
    0,
    vim.api.nvim_get_namespaces()["codex-history"],
    0,
    -1,
    { details = true }
  )
  for _, mark in ipairs(marks) do
    if rows[mark[2] + 1]:find(needle, 1, true) then
      assert(mark[4].hl_group == "CodexHistoryWarning", "warning used a global highlight")
      assert_color(
        namespace(vim.api.nvim_get_current_win()),
        "CodexHistoryWarning",
        "fg",
        "#af3a03"
      )
      return
    end
  end
  error("warning did not have a highlight")
end
local function activate(needle)
  for row, text in ipairs(vim.api.nvim_buf_get_lines(0, 0, -1, false)) do
    if text == needle then
      vim.api.nvim_win_set_cursor(0, { row, 0 })
      vim.api.nvim_feedkeys(vim.keycode("<CR>"), "x", false)
      return
    end
  end
  error("missing item: " .. needle)
end
vim.o.background = "dark"
vim.api.nvim_set_hl(0, "DiagnosticWarn", { fg = "#fbf1c7" })
local global_warning = vim.api.nvim_get_hl(0, { name = "DiagnosticWarn" })
setup({ theme = "light", codex_home = root .. "/does-not-exist-theme-fixture" })
vim.cmd("CodexHistory")
warning_mark("Warning: Codex home does not exist")
setup({ theme = "light" })
vim.cmd("CodexHistory")
wait_contains("demo")
activate("demo")
activate("Build the demo, please.")
warning_mark("malformed record(s) were skipped")
assert(vim.deep_equal(vim.api.nvim_get_hl(0, { name = "DiagnosticWarn" }), global_warning))

-- Validation catches misspelled roles and malformed colors.
local ok, err = pcall(history.setup, { palette = { dark = { acccent = "#ffffff" } } })
assert(not ok and tostring(err):find("unknown role `acccent`", 1, true))
ok, err = pcall(history.setup, { palette = { light = { accent = "blue" } } })
assert(not ok and tostring(err):find("must be exactly #RRGGBB", 1, true))

print("Neovim Gruvbox theme test passed")
vim.cmd("qa!")
