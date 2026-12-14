# ELO-DB-AI: guide

Everything ELO does, in detail: memory, delivery rules, guards, code map, work board, maintenance and evaluation. Start with the [README](../README.md); connecting your coding tool is in [Integrations](INTEGRATIONS.md).

## Why ELO

**Why we use it.** An agent only follows a rule it can see at the moment it acts. Pasting every rule into every prompt wastes context and buries the one that matters; leaving rules out means the agent repeats old mistakes. ELO sends the few rules and decisions that apply to *this* request, *this* project and *this* file, and lists the rest as short pointers. In a blind test on real prompts it beat full rule injection in 74% of the decided cases while sending about a quarter of the bytes (≈1.4 KB vs ≈5.4 KB per prompt).

**Technologies.**

| Part | Technology |
|---|---|
| Engine | Rust (single static binary, no runtime) |
| Memory | SQLite with FTS5 full-text search |
| Code map | tree-sitter (JavaScript/TypeScript and Rust callers, callees, imports; impact of a git diff), plus rust-analyzer when installed (Rust method calls) |
| Integration | MCP server (stdio) + hook adapters for Claude Code, Codex, Gemini CLI, Cursor, GitHub Copilot |
| Optional | static local embeddings (model2vec format), off by default |

**Why it makes coding safer.**

- **Nothing leaves your machine.** No network calls, no telemetry; memory, indexes and logs stay in `.elo/`. The only exception is the manual `elo update` command (from 0.2.0), which runs only when you type it.
- **The right rule before the risky step.** Rules anchored to files (migrations, deploy scripts, config) are delivered right before the agent reads or edits those files.
- **Guards on dangerous commands.** Configurable guards can record, ask for confirmation or block a tool call (e.g. force-push, publishing, deleting).
- **Only you write the laws.** Laws require `--as-user`; the agent cannot create or promote them on its own.
- **No stale or mixed context.** Superseded decisions stop being delivered, and another project's items arrive only as pointers.
- **Secrets stay out of logs.** Prompts are scrubbed of keys and tokens before anything is recorded.
- **Auditable.** `elo explain` and `elo stats` show why each item was sent and whether it was used.

## The problem

Coding agents lose rules and decisions between conversations. Loading every memory into every prompt consumes context and can bring back outdated or unrelated information. A useful memory system needs to deliver the right rule when the agent is about to need it, while keeping the rest available for lookup.

## What ELO does

- **Persistent memory:** stores `law`, `rule`, `decision`, `note` and `pitfall` items in SQLite, with keyword and path triggers, importance, history and scopes (`global`, `project:<name>`, `link:<name>`). Supports search, JSONL import, supersession, expiration and archival.
- **Prompt context:** selects current items using scope, triggers and scores, with byte budgets, layer quotas, session deduplication and pointers to additional context. Notes and decisions have separate limits and default to pointers unless stronger signals justify their full text.
- **Hooks at the point of work:** delivers prompt context, a session-start work summary and file-anchored rules before tool calls. Configurable guards can record matches or request confirmation/block a tool call.
- **Local usefulness scoreboard:** records deliveries, bytes, automatic evidence from subsequent tool inputs and responses, and agent reports of used or ignored items. Owner ratings are legacy records, not the usefulness measure. This is a usage signal, not proof that a rule was followed or a task succeeded.
- **Code map:** incrementally indexes JavaScript and TypeScript (`.js`, `.jsx`, `.mjs`, `.cjs`, `.ts`, `.tsx`) with tree-sitter. Tracks entities, imports, calls, JSX rendering, callbacks and re-exports; queries callers, callees, importers and transitive impact. Reference reports distinguish resolved and unresolved results and report stale files. Rust (`.rs`) is indexed too: functions, methods of `impl` and `trait` blocks (declarations included), types, calls, `use` paths and `mod` declarations. A call is linked only when the language makes the target certain, inside the same cargo target (the library with the main binary, each `src/bin/x`, `tests/x`, `examples/x`, `benches/x`): `f()` to a top-level function of the same file, one a `use` names or one a glob `use` brings in, unless a parameter or any local binding named `f` hides it (`let`, closures, `for`, `if let`, `while let`, `match`); `module::f()` when every module step exists and is declared with `mod` by its parent (`crate::`, `self::`, `super::`, the package name, a child module or a module brought in by `use`; `crate::` starts at the crate root whose `mod` tree holds the file, and is unknown when both `lib.rs` and `main.rs` hold it); a file no `mod` declares is not compiled and gets no edges; `Type::m()` when the type itself is found (in the same file, through a `use`, aliases included, or at its module path) and is defined once in its target with one method of that name there; `Self::m()` and `self.m()` likewise for the type of the enclosing `impl`. With rust-analyzer installed, `elo map sync` also links what is left, `value.m()` included, offline and cached per project. Everything else is listed as unresolved, never guessed. `elo map diff [--base REV] [--depth N] [--json]` lists the functions, methods and types a git diff touches (changed, added or removed) and who calls them, for review requests; run it inside the repository, a linked worktree included (its main checkout's map is used).

`elo map diff` also lists related active memory with matching files or quoted symbols as reasons (up to 20 in text, all in JSON). Memory is read-only; an unavailable store is reported without stopping the diff.
- **Work board:** tracks projects, tasks, dependencies, milestones and handoffs between conversations. Inactive open work can appear as deferred.
- **Recipes and maintenance:** stores reusable procedures as triggered notes; proposes memory consolidation and applies supported changes with a backup.
- **Evaluation:** runs a labelled local benchmark and replays local prompt logs with aggregate output.

## Principles

- **Local storage and processing.** ELO makes no network calls and has no telemetry. Memory, indexes, session state and logs stay under `.elo/`. Hook output is passed to Claude Code; that application's handling of context is separate from ELO's local processing.
- **Explicit context budgets.** Prompt selection uses `workspace.budget_bytes` in `elo.toml`; notes/decisions, file cues and session summaries also have limits. Bytes measure output size, not exact token consumption.
- **User-controlled laws.** Adding or importing laws requires `--as-user`; promotion accepts only user-originated items. Law writes validate size and budget constraints. Maintenance reports duplicate laws for manual review.
- **Inspectable behavior.** `elo explain`, `elo stats` and local logs expose selection and usage. Unresolved code references remain visible.

## Installation

ELO is a Rust program. Install Rust (which includes Cargo) from [rustup.rs](https://rustup.rs), then install ELO:

```sh
# straight from GitHub
cargo install --git https://github.com/anjoscd/elo-db-ai --locked

# or from a local checkout
cargo install --path . --locked
```

This puts `elo` in `~/.cargo/bin`, which rustup adds to your `PATH`. In the workspace you want to manage, run:

```sh
elo init
elo doctor
```

`elo init` creates `.elo/` and an `elo.toml` containing defaults and discovered projects, preserving an existing configuration. Run workspace commands from that workspace's root. Hooks locate the workspace from the event's `cwd`.

## Updating

ELO never updates automatically, runs updates from hooks, or triggers updates through the MCP server. To update the `elo` binary manually:

```sh
# check the current and latest versions without downloading
elo update --check

# install the latest release for your platform
elo update

# install a specific release
elo update --version 0.2.0
```

The command uses the system `curl` (with `--fail --location --proto =https --tlsv1.2`) to download the matching release archive and its `SHA256SUMS`, verifies the SHA-256 digest, extracts the `elo` binary, and atomically replaces the current binary while keeping the previous one as `elo.old`.

## Usage

### Memory and retrieval

```sh
elo add rule --scope global --id rule-tests \
  --title "Test changes" --body "Run the relevant tests after changing behavior." \
  --triggers tests,testing
elo add law --scope global --id law-secrets --as-user \
  --title "Protect secrets" --body "Never commit credentials." \
  --triggers credentials,secrets
elo recall "tests"
elo context global tests --budget 3000
elo explain rule-tests
elo explain --last
elo good rule-tests
elo stats --by kind
elo gain --since 7d
```

`elo bad <id>` records negative feedback. `elo supersede <old> <new>` links a decision or note to its replacement; `elo recall <query> --history` includes inactive items. `elo forget <id>` archives an item and retains its record.

`elo forget <id>` refuses only when a direct predecessor is not archived, and suggests `elo forget --chain <id>`. Use `--chain` to archive the selected item and all transitive predecessors in one transaction, including predecessors reached through archived items. Cycles terminate safely; successors are unchanged. Each newly archived id is printed on its own line, followed by a total. An already archived target is accepted with `--chain` (zero changes if the whole chain is archived); a missing target is an error. Rows and replacement links are retained.

`elo add` saves first and then warns about up to three active items with a similar title and body (or an identical body), so a duplicate can be superseded or forgotten; nothing is changed for you. `elo recall` and `elo map query --contains` understand identifiers: `paymentRetry`, `payment_retry` and `PaymentRetry` find one another. `elo recall` lists items holding every word first; when they are fewer than the limit, items holding only some of the words follow, marked `(some words)` (`partial: true` in JSON), so a question in plain language still finds the item. Question and function words such as `what` or `para` never bring a partial hit on their own. Since 0.3.16, `doctors` also finds `doctor`, items holding more different words of the question rank higher, and a question that names a time (`last week`, `in March`, `semana passada`, `há 3 dias`) prefers items recorded then, on your local calendar; `elo recall yesterday` lists yesterday's items, marked `(by date)`.

Long non-law bodies reach the agent in layers: the hook sends the title and the opening sentence with the command that opens the rest (`… (full: elo context <scope> --ids <id>)`); laws are never summarized. `[hook] full_max_bytes` in `elo.toml` sets the limit (default 360 bytes; 0 sends every body whole). `elo gain` shows, for a window (default 7 days), the bytes delivered, the bytes saved by pointers and excerpts (opened excerpts saved nothing) and what was used; history it cannot prove is reported as not measured, never estimated.

`[hook] law_titles_on_repeat = true` sends unchanged laws by title on repeated pre-tool deliveries within the session; false always sends full bodies. Compaction/session-start (except retained resumes) restores full delivery; real prompts silently skip served laws. `[hook] pointer_min_score = 0.7` filters low-scoring pointers (zero keeps the previous policy).

`[hook] keep_state_on_resume = true` (default) preserves session delivery state when session-start has `source: "resume"`, case-insensitively. Set it to false for the previous reset behavior. Startup, clear, compact, missing and unknown sources still reset state; the compaction event behaves as before. Work blocks and handoffs still run on session-start.

`elo gain` includes the number of pre-tool laws delivered by title and their saved bytes as a separate component of total savings. JSON exposes `law_title_items` and `law_title_saved_bytes`; `--since` filters these records too. Savings compare the rendered full and title lines in bytes and can be negative for very short bodies. Schema 8 adds this history (titles delivered earlier were not recorded, so a store still at schema 7 reports zero); recording errors never block the hook.

Real prompt ranking accepts `[ranking] use_bonus = 0.05`, `unused_penalty = 0.05`, and `recent_bonus = 0.03`; setting all three to zero restores the previous ranking. `elo explain <id>` shows current adjustments; laws, eligibility, abstention and benchmarks are unchanged.

`[hook] max_full_laws = 6` (since 0.3.17) caps the laws delivered in full on keywords alone in one real prompt; laws marked always or tied to a touched file are never held back. The strongest match goes first (a keyword shared by many items weighs less). The rest go out as one line, `+N laws held back on <scope> (id: title, …) → elo context <scope> --ids …`, and stay undelivered, so they come back in full on a later prompt that names them. When four or more laws go out in full, a last line repeats the titles of the first two (`Above all: …`). Laws marked always or with importance 0.95 or more are tagged `law · critical`. Zero turns the cap off; benchmarks keep the previous policy.

`[hook] generic_words = ["site", "plan"]` (since 0.3.18, empty by default) lists the words that are too common in your workspace to say what a prompt is about. A law brought by one of them and nothing else goes out as a title on the same `laws held back` line, once per session, and takes no place among the laws in full. A law marked always or tied to a touched file still goes out in full, and a law matched by a second keyword is treated as before, under `max_full_laws`. Case and accents do not matter. Pick words you see bringing laws that have nothing to do with the prompt; a word shared by many laws is not always generic ("publish" may bring exactly the right ones).

Since 0.3.17, `elo add --paths a,b` sets file triggers, and three event keywords go in `--triggers`. `on:fail` delivers the item in full when a shell command or test fails (the agent's failure event, or output such as `test result: FAILED`, `panicked at`, `error[E…`), once per session. `on:YYYY-MM-DD` delivers it from that day on, as if it were marked always. `on:once` makes an intention: with `--paths`, it is delivered in full the first time the agent touches the file, then it expires (not for laws or rules). Event keywords never match prompt words; unknown `on:` keywords are refused. For Claude Code, run `elo setup` again to add the `PostToolUseFailure` hook.

`elo add --triggers` sets keywords. To supply `always`, import JSONL. For example, save this single line as `memory.jsonl`:

```json
{"id":"rule-auth","kind":"rule","scope":"global","title":"Authentication checks","body":"Validate permissions before changing account data.","keywords":["authentication"],"paths":["src/auth/*"]}
```

```sh
elo import memory.jsonl --dry-run
elo import memory.jsonl
```

Path matching supports exact paths and prefixes ending in `*`. File-like keywords such as `auth.ts` also anchor pre-tool context to matching path components. Configure project and link scopes in `elo.toml`; use `elo discover` to inspect detected projects and worktrees.

### Guards

Add a guard to `elo.toml`, for example:

```toml
[[guard]]
id = "confirm-push"
tool = "Bash"
field = "command"
all = ["git push"]
action = "ask"
message = "Confirm before pushing changes."
enforce = false
```

Matches are recorded in `.elo/shadow/guards.jsonl`. Set `enforce = true` with a live `PreToolUse` hook to return `ask` or `deny`, according to `action`. An optional `law` field references a memory item in the message. Guards are configured explicitly; ELO does not turn prose laws into checks automatically.

### Code map

Run in a workspace containing supported source files:

```sh
elo map sync
elo map query --contains authenticate
elo map query --calls authenticate
elo map query --callees authenticate
elo map query --imports src/auth.ts
elo map query --impact authenticate --depth 3 --json
elo map diff --base main
```

Sync skips build and cache folders (`node_modules`, `target`, `dist`, ...), hidden folders (except `.storybook`, `.vitepress`, `.vuepress`, `.docusaurus`, `.github`) and linked git worktrees (a `.git` file pointing into `.git/worktrees/`), since they are copies of code indexed elsewhere; submodules are indexed. Name a skipped folder with `--target` to index it: it stays in the map on later full syncs and the hook keeps it fresh. Use `elo map sync --target src` to index a subtree. Queries read the existing index; rerun sync to refresh stale files. Resolution is static and may leave dynamic references unresolved.

### Projects, tasks and handoffs

```sh
elo project add demo --path . --name "Demo"
elo milestone add --project demo release "First release"
elo task add --project demo "Review authentication" --milestone release
elo task list --project demo
elo handoff new --project demo --title "Authentication review" \
  --body "Permission checks reviewed; add regression coverage next."
elo handoff list --project demo
```

Use returned task IDs with `elo task update <id> --status in_progress`, `elo task add --project demo "Follow-up" --blocked-by <id>` and `elo task done <id>`. Inspect and close handoffs with `elo handoff show <id>` and `elo handoff close <id>`. Board registration is separate from memory scope configuration in `elo.toml`.

### Recipes and maintenance

```sh
elo recipe add "Verify a change" \
  --step "Run the relevant tests." \
  --step "Review the diff for unintended changes." \
  --keywords tests,review
elo recipe list
elo maintain
elo maintain --apply
elo maintain review                  # proposals made by the agent
elo maintain review --apply 3,4      # apply chosen proposals (laws need an explicit id)
elo maintain review --apply-nonlaw   # apply every pending proposal except laws
elo shadow calibrate                 # score bands vs. observed usage, to tune abstention
```

Recipes require at least two steps and are stored as global notes. The commands use the English option names; the old Portuguese names still work as hidden aliases.

`elo maintain` shows a plan. It also lists active items that cite a code file gone from both the code map and the disk (only paths with a folder and an extension the map reads; function names are not judged), without changing anything. `--apply` first backs up the store, then attempts valid duplicate supersessions, marks expired items and removes old or orphaned automatic usage rows. Similar decisions, notes, laws and rules are suggestions for manual review (`elo supersede` for decisions and notes, `elo forget` for laws and rules); duplicate laws are reported without automatic consolidation. It also reports items whose own text says they replace another one ("substitui", "replaces", "supersedes", "revoga", "revokes", not denied just before by "não", "not", "never" or "nunca", followed within 120 characters by the id of an older item, or by a quoted passage of its title or id, or of at least 12 characters of its text; a law may replace a law or a rule, other kinds only their own kind, in the same scope or with a global one) while the old one is still active, and, separately, items that say they amend another one ("ajusta", "corrige", "amends", "adjusts"), where both stay active. Nothing of this is applied by `--apply`.

`elo maintain review` lists proposals submitted by the agent through MCP. Each one was validated when submitted and is validated again before it is applied, inside a single transaction; only triggers or scope change, never titles or bodies. `elo shadow calibrate` reads the local shadow log, which records whether the selector would have stayed silent on each prompt, and shows, per score band, how often something was used and the proportion of agent reports marked `ignored` for items delivered in the same event (`n/a` without reports).

In real prompts, decisions, rules and notes delivered in full in at least `[workspace] demote_unused_min = 6` distinct events over `demote_unused_days = 14` days become pointers if neither automatic usage nor agent `used` reports exist in that window. Laws are exempt; `0` for the minimum disables this policy. As full deliveries age out, items are tested again. `elo stats` and `elo explain <id>` expose this demotion. Owner ratings are not the usage measure; `demote_bad_min` remains a legacy setting. Benchmark fixtures retain their previous policy.

Items written by an agent (`elo add` without `--as-user`, or the `elo_add` MCP tool) are candidates. Laws are never candidates. A candidate goes in full as usual while on trial; once it has gone in full in `[workspace] candidate_sessions = 3` distinct sessions over the last `demote_unused_days` days without usage evidence, or the owner rated it `elo bad`, it is held back to a pointer until it is confirmed in 3 sessions: sessions with automatic usage or an agent `used` report, plus owner `elo good` ratings, plus sessions in which the agent opened the item within 20 events after it was pointed to in that session (`elo context <scope> --ids <id>` as the shell command itself, not as text, a comment or an argument of another command, or the `elo_context` tool with an `ids` list; `elo explain` shows no item text and does not count). The open counts only when the tool's output shows the beginning of the item's text (its first 30 characters) and the call names at most three ids, and it never counts for an item the owner rated `elo bad`: that one still needs real usage, an agent `used` report or an `elo good`. Real-use pointer lines now name the ids to open; `elo stats` shows how many of the pointers delivered in the period were opened. After an `elo bad`, only what comes later counts (usage from a later second, ratings recorded after it). A candidate held back only for disuse is tried again once its failed trials age out of the window; a contradicted one waits for the confirmations. A touched trigger path still delivers it in full, and `0` disables candidacy. `elo explain <id>` shows the candidate state and `elo stats` counts agent items, confirmed and held back. Items saved with `--as-user` are unaffected.

Non-law items go in full only with a score of at least `[workspace] full_min_score = 0.6`, or when the agent is touching one of their trigger paths; otherwise they are pointers. Decisions also need a specific match in the current prompt: two distinct keywords (function words such as "porque" do not count), or one single-word keyword that is rare among items and reads like a name (capitalised mid-sentence at least as often as in lower case across the store, outside code, or with a digit or hyphen). A global item with a specific match is scored with the proximity of another project, so global decisions and rules can go in full (at most two per prompt). Notes come only from a touched trigger path; otherwise use `elo recall` or `elo context`. At most three pointers are shown per prompt, each item once per session. A name you type in at least 1.4% of your own prompts (counted locally from words only, after 500 prompts, while shadow telemetry is on) needs a second keyword to bring a global item. Raise the value for less noise or lower it for more full items. Each delivery records why it happened (`prompt` or `path`): touching a trigger path counts as usage only after a prompt delivery, and path deliveries never count towards unused demotion.

Set `[workspace] abstain_below = 0.6` to suppress non-law context when the best prompt-triggered non-law candidate (excluding touched-path items) scores below that threshold on real user prompts. It defaults to `0.0` (disabled); laws retain their usual delivery rules, touched-path items and the work board remain available, including touched-path pointers; other pointers and omission notices are suppressed when abstaining. Wordless/image-only fallback selection bypasses the gate. Pre-tool-use delivery and benchmarks are unchanged. Calibrate the threshold with `elo shadow calibrate`: shadow uses the same score and comparison, without a gap heuristic, and uses `workspace.abstain_below` when positive or `shadow.abstain_min_score` otherwise; shadow telemetry records actual `abstained` decisions and `elo stats` reports the abstained prompt percentage when enabled.


## Evaluation

From the ELO checkout:

```sh
elo bench --split test
elo bench --split dev --json /tmp/elo-bench.json
```

The benchmark compares ELO's selector with no injection and a keyword-only reference selector, using labelled fixture events, a fixed event clock and session ordering. It reports:

- Forbidden-item and scope-violation rates.
- Relevance precision and required-item recall: full text, reachable through pointers, and within a session.
- Law coverage and superseded/expired item leaks.
- Output bytes at p50/p95 and abstention accuracy.

These are context-selection measurements, not coding-task success, token savings or latency results. [Evaluation methodology](EVALUATION.md) also describes broader protocols and targets; those are not all implemented by `elo bench`.

Replay a workspace's local prompt log with:

```sh
elo bench --replay .elo/shadow/log.jsonl
```

Replay reads the current memory/configuration and logged events without changing the store. It reports aggregate bytes, full items per event, empty outputs and missing/invalid records. Truncated or redacted prompts and absent tool events limit fidelity; replay has no relevance labels.

## Research

[Research notes](RESEARCH.md) collect the work informing ELO's design. [The specification](SPEC.md) includes design requirements and deferred ideas; this guide describes the implemented CLI behavior.

## Contributing

Open an issue with a reproducible example or submit a focused pull request. Keep private memories and workspace logs out of reports. For code changes, add relevant tests and run:

```sh
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
```

For selector changes, compare benchmark output and explain the effect. Contributions must be original or compatible with the project's license.

## License and forks

[Functional Source License 1.1, ALv2 Future License (FSL-1.1-ALv2)](../LICENSE). In short:

- **Free to use:** individuals and companies may use, modify and **fork** ELO, including at work and inside their own products and projects.
- **Not allowed without a license from the author:** offering ELO itself, or a product or service that **competes** with it (for example selling it, or hosting it as a paid service). For a commercial license, contact the author through [GitHub issues](https://github.com/anjoscd/elo-db-ai/issues).
- **Becomes Apache 2.0:** each version turns into Apache License 2.0 two years after its release.
- **Credit is required:** forks and changed copies must keep the [LICENSE](../LICENSE) and [NOTICE](../NOTICE) files, credit **ELO-DB-AI by anjoscd** (https://github.com/anjoscd/elo-db-ai) and state which files were changed.

## LongMemEval retrieval benchmark

Download `longmemeval_s_cleaned.json` and `longmemeval_oracle.json` from
https://huggingface.co/datasets/xiaowu0162/longmemeval-cleaned separately, and keep
them outside the repository. Once downloaded, evaluation requires no network:

```sh
cargo build --release --offline
/path/to/elo bench --longmemeval /data/longmemeval_s_cleaned.json --json /tmp/lme-s.json
/path/to/elo bench --longmemeval /data/longmemeval_oracle.json --k 5 10 --limit 20
```

Run from a temporary directory. This mode never discovers a workspace store:
each question gets a temporary database, removed after evaluation. Each haystack
session becomes one global note, with a neutral date title and all turns in order
as `role: content`. Evidence annotations and answers are not indexed. Session dates
set note timestamps; the question date sets the recall clock. Importance remains
at its default. Ranking uses the same engine as `elo recall`: every-word matches first, then
items holding some of the words. Inserts are batched in one transaction per question.
Reference run (LongMemEval_S, 470 questions, about 130 s in release): recall_any@5
0.981, recall_all@5 0.875, ndcg@5 0.901; recall_any@10 0.989 (0.3.15: 0.970, 0.855,
0.894; 0.983). Set `ELO_LONGMEMEVAL_DUMP=<file>` to write one JSON line per question
(question, evidence, top 10 sessions and their dates) for error analysis.

Questions ending in `_abs` are excluded before `--limit` (which counts eligible
questions). Default cutoffs are 5 and 10; `--k` accepts positive integers separated
by spaces or commas. The table and JSON contain question counts, elapsed seconds,
and macro averages overall and by `question_type`: `recall_any@k` means at least
one evidence session is retrieved, `recall_all@k` means all are retrieved, and
`ndcg@k` uses binary relevance with logarithmic rank discount and ideal ordering.
Repeated session IDs are deduplicated in ranking before applying cutoffs.
No hits score zero. Invalid or missing evidence sessions are rejected. Progress
is written to stderr every 50 evaluated questions. Total time includes loading;
per-type time covers indexing, retrieval and temporary-store cleanup.

This measures **retrieval recall, not answer accuracy**. Published memory-system
scores often measure answer accuracy with a judge model and are not directly
comparable. The oracle file has a different candidate pool; report it separately.
Without `--longmemeval`, the existing benchmark is unchanged.
