# ELO-DB-AI: integrations

Connecting ELO to your editor or coding tool: the MCP server, hooks, and exporting laws to each tool's rule files. Start with the [README](../README.md); the full behavior is in the [Guide](GUIDE.md).

## Use in any IDE (MCP)

The server speaks MCP 2026-07-28 and legacy versions 2025-11-25, 2025-06-18, 2025-03-26, and 2024-11-05.

Run `elo mcp` to expose ELO over MCP stdio to compatible clients, independently of the model. First run `elo init` in the workspace and put `elo` on the client's `PATH`. The server finds the nearest ancestor containing `.elo/`; use `--root` when the client starts elsewhere. Merge the configuration below into existing settings and replace `/path/to/workspace` with the absolute workspace path.

**VS Code — `.vscode/mcp.json`**

```json
{
  "servers": {
    "elo": {
      "type": "stdio",
      "command": "elo",
      "args": ["mcp", "--root", "/path/to/workspace"]
    }
  }
}
```

**Cursor — `.cursor/mcp.json`**

```json
{
  "mcpServers": {
    "elo": {
      "command": "elo",
      "args": ["mcp", "--root", "/path/to/workspace"]
    }
  }
}
```

**Codex CLI — `~/.codex/config.toml`**

```toml
[mcp_servers.elo]
command = "elo"
args = ["mcp", "--root", "/path/to/workspace"]
```

**Gemini CLI — `.gemini/settings.json`**

```json
{
  "mcpServers": {
    "elo": {
      "command": "elo",
      "args": ["mcp", "--root", "/path/to/workspace"]
    }
  }
}
```

Tools: `elo_recall` searches memories; `elo_context` reads a scope or topic; `elo_add` saves text (default kind `note`, scope `global`, optional `keywords` and `paths`); `elo_explain` explains an item; `elo_map` queries the code map; `elo_feedback` lets the agent report which delivered ids it used or ignored (`used` prevents unused-item demotion during the configured window; only ids delivered in the same session are accepted); `elo_maintain_catalog` and `elo_maintain_propose` let the agent suggest maintenance (paths, always-on, scope, merges), validated and kept pending until you review it. Writes have agent origin, so laws are refused. Run `elo map sync` before map queries. Other MCP stdio clients use the same command and arguments; tool availability also depends on the client's MCP support.

### Claude Code hooks

Merge this `hooks` block into `~/.claude/settings.json`, preserving existing settings and hooks:

```json
{
  "hooks": {
    "UserPromptSubmit": [
      { "hooks": [{ "type": "command", "command": "elo hook user-prompt-submit --live" }] }
    ],
    "SessionStart": [
      { "hooks": [{ "type": "command", "command": "elo hook session-start --live" }] }
    ],
    "PreToolUse": [
      { "matcher": "*", "hooks": [{ "type": "command", "command": "elo hook pre-tool-use --live" }] }
    ],
    "PostToolUse": [
      { "matcher": "*", "hooks": [{ "type": "command", "command": "elo hook post-tool-use --live" }] }
    ]
  }
}
```

| Event | Behavior |
|---|---|
| `UserPromptSubmit` | Selects memory and returns context; records the selection locally. |
| `SessionStart` | Resets delivery state and returns open handoffs and in-progress/blocked tasks for the active board project, when available. |
| `PreToolUse` | Checks guards and delivers items anchored to the file a tool is about to touch. |
| `PostToolUse` | Updates session state and automatic usage evidence; emits no context. |

Use `--shadow` instead of `--live` to process events without returning context or permission decisions. Without either flag, hooks do nothing. Hook errors are handled silently and exit successfully; guards are lexical checks, not a security sandbox.

Prompt logs in `.elo/shadow/log.jsonl` contain selected context and truncated prompt text. Credential-like prompts are redacted heuristically, without a guarantee of removing every secret. Keep `.elo/` private and out of version control.

## Other coding tools

| Tool | Hooks | MCP (`elo mcp`) | Exported rules |
| --- | --- | --- | --- |
| Claude Code | Yes (default format) | Yes | AGENTS.md |
| Codex | Yes | Yes | AGENTS.md |
| Gemini CLI | Yes | Yes | GEMINI.md |
| Cursor | Yes | Yes | .cursor/rules/*.mdc + AGENTS.md |
| Copilot CLI / agent | Yes | Yes | .github/copilot-instructions.md, .github/instructions/*.instructions.md + AGENTS.md |
| VS Code | — | Yes | Copilot format |
| Windsurf | — | Yes | .devin/rules/*.md + AGENTS.md |
| Cline | — | — | .clinerules/*.md + AGENTS.md |
| Zed / JetBrains | — | Yes | AGENTS.md (load manually if needed) |

```sh
elo setup codex                 # print file paths and configuration snippets
elo setup cursor --project     # project configuration; does not write files
elo hook BeforeAgent --live --format gemini
elo export --format todos --dry-run
elo export --format cursor --output . --scope project:api
```

`elo hook --format claude|codex|gemini|cursor|copilot` accepts each tool's native event names and the existing kebab-case names. Unknown events are silent. Gemini emits JSON only; its BeforeTool event cannot inject context. Cursor's beforeSubmitPrompt returns `{"continue":true}`; Copilot's userPromptSubmitted is silent. Both record the prompt and defer its context to postToolUse, with the work block shown once per project in the session. SessionStart can show that block earlier. Codex apply_patch and Gemini write_file/replace keep an existing code map current; Cursor uses afterFileEdit.

Guards remain in shadow mode unless configured with `enforce = true`. Enforced denials use each tool's protocol; Claude and Codex return exit code 0 with JSON `hookSpecificOutput.permissionDecision: "deny"`. Both preserve `ask`; other formats do not convert it into a denial.

`elo setup` prints hooks and MCP configuration, headed by the destination file path. Merge the snippets into existing configuration. Copilot hooks use `~/.copilot/hooks/elo.json`, or `.github/hooks/elo.json` with `--project`; JetBrains configuration is pasted in its MCP settings UI. The MCP snippets expect an ELO build providing `elo mcp`; setup does not implement or start the server.

`elo export --format agents|cursor|copilot|windsurf|windsurf-legacy|cline|gemini|todos` exports active, unexpired laws. The default is `agents`, the output folder defaults to the current directory, and `--scope` matches the exact stored scope. Always/keyword laws go in AGENTS.md (and GEMINI.md for Gemini); keyword conditions remain readable text. Path laws use native glob rules, including both `folder/migrations*` and `folder/migrations*/**` for ELO prefix paths. Native rule formats also emit AGENTS.md for keyword laws; configure your tool to load it when necessary.

Shared files preserve all text outside `<!-- elo:begin -->` / `<!-- elo:end -->`. Invalid or duplicate markers and symlinks stop the export without changing files. Files named `elo-*` in the selected rule directories are owned by ELO and may be regenerated or removed when obsolete; keep custom rules under other names. Cursor's `elo.mdc` also preserves text outside ELO markers. A scoped export preserves native files belonging to active laws in other scopes, but replaces the shared ELO block with the selected scope. Repeated exports are idempotent; `--dry-run` lists writes and removals without performing them.

Windsurf / Devin Desktop: `elo setup windsurf` prints both the current global MCP path `~/.config/devin/mcp_config.json` and the legacy path `~/.codeium/windsurf/mcp_config.json`, including with `--project`. `elo export --format windsurf` writes `.devin/rules`; use `--format windsurf-legacy` for `.windsurf/rules`. `todos` selects the current layout only. Existing `.clinerules` files receive a marked ELO block; otherwise export uses the supported `.clinerules/` directory. Symlink checks apply to the output folder and its descendants, not its system ancestors.
