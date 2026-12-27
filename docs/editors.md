# Editor Setup

leansail is verified with Emacs 31.1 / Eglot 1.24.31 and the built-in LSP client of Neovim 0.12.6. Put `leansail` on `PATH` and open a file in a Lean 4.35.0 project. With dependency libraries (such as Mathlib), change the server command to `lake env leansail serve`.

## Emacs / Eglot

```elisp
(require 'eglot)
(define-derived-mode leansail-lean-mode prog-mode "Lean")
(add-to-list 'auto-mode-alist '("\\.lean\\'" . leansail-lean-mode))
(add-to-list 'eglot-server-programs
             '(leansail-lean-mode . ("leansail" "serve")))
(add-hook 'leansail-lean-mode-hook #'eglot-ensure)
(add-hook 'kill-emacs-hook #'eglot-shutdown-all)
```

Emacs 31 Flymake diagnoses files only in trusted projects. Add your project with `M-x customize-option RET trusted-content`.

| Feature | Command |
| --- | --- |
| Diagnostics list | `M-x flymake-show-buffer-diagnostics` |
| Hover | ElDoc |
| Go to definition | `M-.` |
| Completion | `C-M-i` |

If `lean4-mode` is installed, register Eglot and the hook on `lean4-mode` instead of `leansail-lean-mode`.

To show the goal at point:

```elisp
(defun leansail-show-goal ()
  (interactive)
  (let ((goal (jsonrpc-request (eglot-current-server) :$/lean/plainGoal
                               (eglot--TextDocumentPositionParams))))
    (with-help-window "*Lean goal*"
      (princ (plist-get goal :rendered)))))
```

## Neovim / built-in LSP

```lua
vim.filetype.add({ extension = { lean = "lean" } })
vim.api.nvim_create_autocmd("FileType", {
  pattern = "lean",
  callback = function()
    vim.lsp.start({
      name = "leansail",
      cmd = { "leansail", "serve" },
      root_dir = vim.fs.root(0, { "lakefile.toml", "lakefile.lean", "lean-toolchain", ".git" }),
      exit_timeout = 10000,
    })
  end,
})
```

`exit_timeout` controls how long (in milliseconds) Neovim waits for the `shutdown` response and `exit` when quitting. In Neovim 0.12.6 the default is `false`, which makes that wait `0`.

| Feature | Command |
| --- | --- |
| Diagnostics list | `vim.diagnostic.setloclist()` |
| Hover | `K` |
| Go to definition | `vim.lsp.buf.definition()` |
| Completion | `C-x C-o` in insert mode |

To show the goal at point:

```lua
vim.api.nvim_create_user_command("LeanGoal", function()
  local client = assert(vim.lsp.get_clients({ bufnr = 0, name = "leansail" })[1])
  local params = vim.lsp.util.make_position_params(0, client.offset_encoding)
  client:request("$/lean/plainGoal", params, function(err, result)
    assert(not err, vim.inspect(err))
    if result and result.rendered then
      vim.lsp.util.open_floating_preview(vim.split(result.rendered, "\n"), "markdown", {})
    end
  end, 0)
end, {})
```
