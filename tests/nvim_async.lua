-- Deterministic navigation races: callbacks are released explicitly, no real
-- processes or histories are used. Run: nvim --headless -u NONE -l tests/nvim_async.lua
local root = vim.env.CODEX_HISTORY_ROOT or vim.fn.getcwd()
vim.opt.runtimepath:append(root)
local requests, pickers = {}, {}
vim.notify = function() end
vim.system = function(args, _, callback)
  requests[#requests + 1] = { args = args, callback = callback }
  return {}
end
package.preload["fzf-lua"] = function()
  return {
    fzf_exec = function(entries, opts)
      pickers[#pickers + 1] = { entries = entries, opts = opts }
    end,
  }
end
local history = require("codex_history")
local registry = {
  protocol_version = 1,
  backends = {
    { id = "codex", label = "Codex" },
    { id = "pi", label = "Pi" },
  },
}
local function catalog(backend)
  return {
    protocol_version = 1,
    backend = backend,
    backend_label = backend == "pi" and "Pi" or "Codex",
    warnings = {},
    workspaces = {
      {
        name = "workspace-" .. backend,
        path = "/work/" .. backend,
        sessions = {
          { id = backend .. "-id", title = backend .. " reply", workspace = "/work/" .. backend },
        },
      },
    },
  }
end
local function search(backend)
  return {
    protocol_version = 1,
    backend = backend,
    candidates = {
      {
        backend = backend,
        session_id = backend .. "-id",
        session_title = backend .. " reply",
        workspace = "/work/" .. backend,
        kind = "answer",
        text = "Saved reply",
        event_index = 0,
      },
    },
  }
end
local function drain()
  local done = false
  vim.schedule(function()
    done = true
  end)
  assert(
    vim.wait(1000, function()
      return done
    end, 1),
    "scheduled callbacks did not run"
  )
end
local function complete(request, data)
  request.callback({ code = 0, stdout = vim.json.encode(data) })
  drain()
end
local function contents()
  return table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, false), "\n")
end
local function contains(text)
  assert(contents():find(text, 1, true), "expected page to contain " .. text .. ": " .. contents())
end
local function activate(text)
  for row, line in ipairs(vim.api.nvim_buf_get_lines(0, 0, -1, false)) do
    if line == text then
      vim.api.nvim_win_set_cursor(0, { row, 0 })
      vim.api.nvim_feedkeys(vim.keycode("<CR>"), "x", false)
      return
    end
  end
  error("missing selectable item: " .. text)
end
local function last_request(command, backend)
  local request = requests[#requests]
  assert(vim.tbl_contains(request.args, command), "wrong command: " .. vim.inspect(request.args))
  local selected
  for i, arg in ipairs(request.args) do
    if arg == "--backend" then
      selected = request.args[i + 1]
    end
  end
  assert(selected == backend, "wrong backend: " .. vim.inspect(request.args))
  return request
end

history.setup({ command = "synthetic-history", open_cmd = "enew" })
history.open()
local buf = vim.api.nvim_get_current_buf()
assert(#requests == 1)
complete(last_request("backends", nil), registry)
contains("2 backends")
history.search_all()
assert(#requests == 1, "search before choosing a backend scanned the Codex default")

-- Back while initial catalog loads must return to the picker, not close it.
activate("Pi")
local abandoned = last_request("catalog", "pi")
history.back()
assert(vim.api.nvim_buf_is_valid(buf), "Back during catalog loading closed the picker browser")
contains("2 backends")
complete(abandoned, catalog("pi"))
contains("2 backends")

-- Refresh during loading retries the chosen catalog; older completion is stale.
activate("Pi")
local superseded = last_request("catalog", "pi")
history.refresh()
local current = last_request("catalog", "pi")
assert(superseded ~= current)
complete(superseded, catalog("pi"))
contains("Loading Pi workspaces")
complete(current, catalog("pi"))
contains("/work/pi")

-- A detached search that finishes after Back cannot open a picker or transcript.
history.search_all()
local abandoned_search = last_request("search", "pi")
history.back()
local count = #requests
complete(abandoned_search, search("pi"))
assert(#pickers == 0, "abandoned search opened a picker")
assert(#requests == count)
contains("2 backends")

-- A picker already displayed must also lose authority on backend navigation.
activate("Pi")
complete(last_request("catalog", "pi"), catalog("pi"))
history.search_all()
complete(last_request("search", "pi"), search("pi"))
local old_picker = pickers[#pickers]
assert(old_picker)
history.back()
activate("Codex")
complete(last_request("catalog", "codex"), catalog("codex"))
count = #requests
old_picker.opts.fn_selected({ old_picker.entries[1] })
drain()
assert(#requests == count, "stale Pi picker launched a transcript through the new backend")
contains("/work/codex")

-- Back during transcript load should show sessions, and late results stay stale.
activate("workspace-codex")
activate("codex reply")
local abandoned_transcript = last_request("transcript", "codex")
history.back()
contains("1 sessions")
complete(abandoned_transcript, {
  protocol_version = 1,
  mode = "answers",
  session = catalog("codex").workspaces[1].sessions[1],
  events = { { kind = "answer", text = "STALE_TRANSCRIPT" } },
})
contains("1 sessions")
assert(not contents():find("STALE_TRANSCRIPT", 1, true))

-- Same generation protection for vim.ui.select fallback, not only fzf-lua.
package.loaded["fzf-lua"] = {}
local choose, choices
vim.ui.select = function(items, _, callback)
  choices, choose = items, callback
end
history.search()
assert(choose and #choices == 1)
history.back()
count = #requests
choose(choices[1])
assert(#requests == count, "stale vim.ui.select result reopened a session after Back")
contains("/work/codex")

print("Neovim delayed navigation regression tests passed")
vim.cmd("qa!")
