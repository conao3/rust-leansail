# Coding Agents over MCP

Start `leansail mcp` in the project root. It accepts the same backend and shutdown options as `leansail serve`. Send one JSON-RPC message per line on stdin. After `initialize` and `notifications/initialized`, use `tools/list` and `tools/call`. The first tool call starts a single LSP host that keeps documents open until stdin closes.

## Tools

| Tool | Arguments | Result |
| --- | --- | --- |
| `status` | None | Workspace root and open document versions by URI |
| `diagnostics` | `path` | Document version and diagnostics after elaboration |
| `hover` | `path`, `line`, `character` | Lean hover result |
| `goal_state` | `path`, `line`, `character` | Lean plain goals |
| `apply_checked_edit` | `path`, `version`, `text` | Whether the edit was saved, current version, and candidate diagnostics |

Use workspace-relative paths to existing Lean files. Lines and UTF-16 character offsets start at zero. Results are returned as JSON in MCP text content.

## Checked Edits

Call `diagnostics` before editing and pass its returned version with the full replacement text:

```json
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"apply_checked_edit","arguments":{"path":"Example.lean","version":1,"text":"def answer : Nat := 42\n"}}}
```

The server elaborates the candidate in memory and saves it by atomic rename after receiving versioned diagnostics without errors. It checks the original file again before saving. A stale version, missing diagnostics, Lean error, or concurrent file change yields `isError`. A rejected candidate restores the buffer with a new version; query `diagnostics` again before retrying.
