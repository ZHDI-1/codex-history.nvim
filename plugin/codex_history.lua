if vim.g.loaded_codex_history then
  return
end
vim.g.loaded_codex_history = 1

require("codex_history")._register_commands()
