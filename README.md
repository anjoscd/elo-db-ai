<div align="center">

# ELO-DB-AI

**Memory for coding agents: the right rule, at the right moment, on your machine.**

[![CI](https://github.com/anjoscd/elo-db-ai/actions/workflows/ci.yml/badge.svg)](https://github.com/anjoscd/elo-db-ai/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/anjoscd/elo-db-ai)](https://github.com/anjoscd/elo-db-ai/releases/latest)
[![License: FSL-1.1-ALv2](https://img.shields.io/badge/license-FSL--1.1--ALv2-blue)](LICENSE)

[Quick start](#quick-start) · [How it works](#how-it-works) · [Connect your app](#connect-your-app) · [Commands](#common-commands) · [Docs](#documentation) · [Português](README.pt-BR.md)

</div>

---

Coding agents forget your rules between conversations. Pasting every rule into every prompt is not better: the rule that matters gets lost among the others. **ELO keeps your rules and decisions in a local database and gives the agent only the ones that apply to what it is doing right now.**

Works with Claude Code, Codex, Gemini CLI, Cursor, GitHub Copilot and any editor that speaks MCP. One Rust binary (`elo`), no account, no network.

## Why ELO

|  | One big rules file | ELO |
|---|---|---|
| What the agent receives | Every rule, on every prompt | Only what applies to this prompt and this file |
| Size per prompt (blind test) | ≈5.4 KB | ≈1.4 KB |
| A rule about one file | Lost in the middle of the list | Delivered right before that file is touched |
| Old decisions | Stay until someone deletes them | Replaced ones stop being sent |
| Risky commands | Up to the agent | Guards can ask first or block |
| Where your data lives | Wherever the file goes | Only in `.elo/` on your machine |

In a blind test on real prompts, ELO's selection beat pasting every rule in **74%** of the decided cases, with about a quarter of the bytes.

## How it works

```mermaid
flowchart LR
    A[You write a prompt] --> B[ELO picks what applies:<br/>project, keywords, files]
    B --> C[The agent works<br/>with only that context]
    C --> D{The agent is about to<br/>edit a file or run a command}
    D --> E[ELO sends the rules for that file<br/>and checks the guards]
    E --> C
```

For example, right before the agent opens `db/migrations/0042_orders.sql`, it receives:

```text
[law · project:api · via file db/migrations/*] law-migrations: Never edit an applied migration; add a new one.
```

And a prompt about deploying brings only what applies to deploys, plus short pointers the agent can open if it needs them:

```text
[law · global · via keyword] law-deploy: Run the full test suite before any deploy.
+2 more on project:api (deploy-checklist: Deploy checklist, dec-staging: Staging first) → elo context project:api --ids deploy-checklist,dec-staging
```

## Quick start

**1. Install.** Download the archive for your system from [Releases](https://github.com/anjoscd/elo-db-ai/releases/latest) (macOS and Linux, Intel and ARM, with `SHA256SUMS`) and put `elo` on your `PATH`. Or build it with Rust ([rustup.rs](https://rustup.rs)):

```sh
cargo install --git https://github.com/anjoscd/elo-db-ai --locked
```

**2. Create the memory** in the folder you work in, and write your first law:

```sh
elo init
elo add law --scope global --as-user --id law-secrets \
  --title "Protect secrets" --body "Never commit credentials." \
  --triggers credentials,secrets
```

```text
added law law-secrets
```

**3. Connect your coding tool.** `elo setup` prints the configuration and the file it goes in:

```sh
elo setup claude    # or: codex, gemini, cursor, copilot, vscode, windsurf, zed, jetbrains
```

```text
# ~/.claude/settings.json
{
  "hooks": {
  ...
```

Merge it into that file, and the next prompt that mentions credentials carries the law. Run `elo doctor` any time to check the setup.

## Features

- 🧠 **Memory with kinds and scopes.** Laws, rules, decisions, notes and pitfalls, global or per project, found by keyword or by file path. [More](docs/GUIDE.md#memory-and-retrieval)
- 🎯 **Small, targeted context.** Each prompt has a byte budget; what does not fit goes as a one-line pointer.
- 📁 **Rules tied to files.** A rule about `migrations/` arrives before the agent touches a migration, not on every prompt.
- 🛡️ **Guards.** Record, ask or block risky commands such as force-push, publishing or deleting. [More](docs/GUIDE.md#guards)
- 🗺️ **Code map.** Who calls what in JavaScript, TypeScript and Rust (using rust-analyzer when installed), and what a git diff touches. [More](docs/GUIDE.md#code-map)
- 📋 **Work board.** Projects, tasks and handoffs that carry over from one conversation to the next. [More](docs/GUIDE.md#projects-tasks-and-handoffs)
- 🔍 **Explainable.** `elo explain` shows why each item was sent; `elo stats` shows what was actually used.

## Connect your app

| App | Connection | Rules arrive | Where it is configured | Setup |
|---|---|:---:|---|---|
| Claude Code | Hooks + MCP | Automatically | `~/.claude/settings.json`, `~/.claude.json` | `elo setup claude` |
| Claude (desktop app) | MCP | When the agent asks | `claude_desktop_config.json` | Edit the file |
| Codex CLI | Hooks + MCP | Automatically | `~/.codex/hooks.json`, `~/.codex/config.toml` | `elo setup codex` |
| Codex (desktop app, IDE extension) | MCP | When the agent asks | `~/.codex/config.toml` (shared with the CLI) | `elo setup codex` |
| Gemini CLI | Hooks + MCP | Automatically | `~/.gemini/settings.json` | `elo setup gemini` |
| Antigravity | MCP | When the agent asks | `~/.gemini/config/mcp_config.json` | Edit the file |
| GitHub Copilot CLI | Hooks + MCP | Automatically | `~/.copilot/hooks/elo.json`, `.vscode/mcp.json` | `elo setup copilot` |
| VS Code | MCP | When the agent asks | `mcp.json` in your VS Code user folder | `elo setup vscode` |
| Cursor | Hooks + MCP | Automatically | `~/.cursor/hooks.json`, `~/.cursor/mcp.json` | `elo setup cursor` |
| Orca | Through the agents it runs | Automatically | Each agent's own files | Set up each agent |
| Windsurf · Zed · JetBrains | MCP | When the agent asks | Printed by `elo setup` | `elo setup windsurf` / `zed` / `jetbrains` |
| Grok Build (terminal) | MCP | When the agent asks | Grok Build's MCP settings | `grok mcp add` |
| Grok (web and mobile app) | ❌ Not supported | — | — | — |

**Before any of them:** install ELO and run `elo init` in your workspace ([Quick start](#quick-start)). `elo setup <tool>` writes nothing: it prints each block with the file it goes in, for you to merge. Restart the app after changing its configuration.

**"Automatically" or "when the agent asks"?** With hooks, ELO hands the agent the rules that apply before every prompt and before every file it touches. With MCP only, the agent has to call ELO itself, so add this line to the app's project instructions:

```text
At the start of each task, call elo_recall with the main words of the task and follow every law it returns.
```

<details>
<summary><b>Claude Code</b></summary>

```sh
elo setup claude
```

It prints two blocks. Merge the first (hooks) into `~/.claude/settings.json` and the second (MCP) into `~/.claude.json`, keeping what is already there. Start a new session: from then on, every prompt carries the rules that apply.

</details>
<details>
<summary><b>Claude (desktop app)</b></summary>

Open Settings → Developer → Edit Config, or the file directly:

- macOS: `~/Library/Application Support/Claude/claude_desktop_config.json`
- Windows: `%APPDATA%\Claude\claude_desktop_config.json`

Add ELO, using the full path to `elo` (find it with `which elo`; the app does not see your terminal's `PATH`):

```json
{
  "mcpServers": {
    "elo": {
      "command": "/full/path/to/elo",
      "args": ["mcp", "--root", "/path/to/workspace"]
    }
  }
}
```

Restart Claude. ELO's tools appear in the tools menu of a new chat.

</details>
<details>
<summary><b>Codex (CLI, desktop app and IDE extension)</b></summary>

```sh
elo setup codex
```

Merge the hooks block into `~/.codex/hooks.json` (used by Codex CLI) and the MCP block into `~/.codex/config.toml`. The desktop app and the IDE extension read that same `config.toml`, so one setup serves all three ([Codex MCP docs](https://developers.openai.com/codex/mcp)):

```toml
[mcp_servers.elo]
command = "elo"
args = ["mcp", "--root", "/path/to/workspace"]
```

</details>
<details>
<summary><b>Gemini CLI</b></summary>

```sh
elo setup gemini
```

Merge the printed block (hooks and MCP together) into `~/.gemini/settings.json`.

</details>
<details>
<summary><b>Antigravity</b></summary>

In the app: agent panel → MCP Servers → Manage MCP Servers → View raw config. Or edit `~/.gemini/config/mcp_config.json` (all projects) or `.agents/mcp_config.json` (one project) ([Antigravity MCP docs](https://antigravity.google/docs/mcp)):

```json
{
  "mcpServers": {
    "elo": {
      "command": "/full/path/to/elo",
      "args": ["mcp", "--root", "/path/to/workspace"]
    }
  }
}
```

</details>
<details>
<summary><b>GitHub Copilot CLI</b></summary>

```sh
elo setup copilot
```

Save the hooks block as `~/.copilot/hooks/elo.json` (or `.github/hooks/elo.json` with `elo setup copilot --project`) and merge the MCP block into `.vscode/mcp.json`.

</details>
<details>
<summary><b>VS Code</b></summary>

```sh
elo setup vscode
```

Merge the block into the `mcp.json` of your VS Code user folder (the command prints its path; on macOS `~/Library/Application Support/Code/User/mcp.json`), or into `.vscode/mcp.json` for one project. Note that VS Code uses `servers`, not `mcpServers`:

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

</details>
<details>
<summary><b>Cursor</b></summary>

```sh
elo setup cursor
```

Merge the hooks block into `~/.cursor/hooks.json` and the MCP block into `~/.cursor/mcp.json` (or `.cursor/mcp.json` for one project). With hooks, the rules arrive on their own.

</details>
<details>
<summary><b>Orca</b></summary>

Orca runs Claude Code, Codex, Gemini CLI and Copilot in its own terminals, and each agent keeps reading its own configuration. Set ELO up for each agent you use there (`elo setup claude`, `elo setup codex`, ...): it works inside Orca with no extra step.

</details>
<details>
<summary><b>Windsurf, Zed and JetBrains</b></summary>

```sh
elo setup windsurf    # ~/.config/devin/mcp_config.json (and the legacy ~/.codeium/windsurf/mcp_config.json)
elo setup zed         # ~/.config/zed/settings.json, under "context_servers"
elo setup jetbrains   # paste into Settings → Tools → AI Assistant → MCP
```

</details>
<details>
<summary><b>Grok Build (terminal)</b></summary>

Add ELO as a local (stdio) server with `grok mcp add`: command `elo`, arguments `mcp --root /path/to/workspace` ([Grok Build MCP guide](https://docs.x.ai/build/features/mcp-servers)).

</details>
<details>
<summary><b>Grok (web and mobile app): why it is not supported</b></summary>

Grok's connectors run on xAI's servers and only reach an MCP server published on the internet ([xAI docs](https://docs.x.ai/grok/connectors/custom-mcp-tunneling)). ELO runs only on your machine and opens no network port, on purpose: exposing it through a tunnel would make your memory reachable from outside.

</details>

More options for every tool (project-level files, rule export, hook events): [Integrations](docs/INTEGRATIONS.md).

## Common commands

| Task | Command |
|---|---|
| Save a rule | `elo add rule --scope global --title "..." --body "..." --triggers a,b` |
| Save a law (only you can) | `elo add law --as-user ...` |
| Search the memory | `elo recall "deploy"` |
| See why something was sent | `elo explain --last` |
| See what the memory saved | `elo gain` |
| Index the code | `elo map sync` |
| Who calls a function | `elo map query --calls authenticate` |
| What a diff touches | `elo map diff --base main` |
| Track a task | `elo task add --project api "Review auth"` |
| Update ELO | `elo update` |

All commands and options: [Guide](docs/GUIDE.md).

## Privacy and safety

- **Nothing leaves your machine.** No network calls, no telemetry. Memory, indexes and logs stay in `.elo/`. The only exception is `elo update`, and only when you type it.
- **Only you write laws.** Laws need `--as-user`; the agent cannot create or promote them.
- **Agent notes are on trial.** What the agent saves goes in as a candidate and is held back if it is never used.
- **Secrets stay out of logs.** Keys and tokens are scrubbed from prompts before anything is recorded.

## FAQ

**Does it replace `AGENTS.md` or `CLAUDE.md`?**
It can feed them: `elo export` writes your laws into each tool's rule files. Beyond that, ELO delivers everything else at the moment it applies, instead of all at once.

**Which models does it work with?**
Any. ELO talks to the coding tool (hooks and MCP), not to the model.

**Does it slow the agent down?**
The prompt hook usually answers in tens of milliseconds, and the context it adds is small.

**What if the agent saves something wrong?**
It goes in as a candidate, never as a law, and is held back when it goes unused. `elo forget <id>` archives anything.

## Documentation

| Document | What is in it |
|---|---|
| [Guide](docs/GUIDE.md) | Every feature and command in detail |
| [Integrations](docs/INTEGRATIONS.md) | MCP, hooks and setup for each tool |
| [Specification](docs/SPEC.md) | Design requirements and limits |
| [Evaluation](docs/EVALUATION.md) | How ELO is measured |
| [Changelog](CHANGELOG.md) | What changed in each release |

## Contributing

Issues and focused pull requests are welcome. Run `cargo fmt --check`, `cargo test` and `cargo clippy --all-targets -- -D warnings` before sending. Details in [Contributing](docs/GUIDE.md#contributing).

## License

[FSL-1.1-ALv2](LICENSE): free to use, change and fork, at work too; not to resell ELO or offer a competing service. Each version becomes Apache 2.0 two years after its release. Forks keep the [LICENSE](LICENSE) and [NOTICE](NOTICE) and credit **ELO-DB-AI by anjoscd**. [Full terms](docs/GUIDE.md#license-and-forks), including commercial licensing.
