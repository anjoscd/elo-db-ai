# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [0.3.15]

### Added

- Release pages now carry the version's CHANGELOG section as their notes; the release job fails when the section is missing.
- Preserve hook session state on resume by default (`keep_state_on_resume`), and record pre-tool law-title deliveries in schema 8 for `elo gain` counts and byte savings.
- Fix `elo forget` to allow archived predecessors and add transactional `elo forget --chain <id>` for all transitive predecessors, with cycle protection and retained tombstones.
- Add offline LongMemEval session retrieval benchmarks (`elo bench --longmemeval`) with isolated temporary stores, per-type metrics and JSON reports.
- `elo recall` (CLI and MCP) fills results with items holding only some of the query words, after every full match and marked as partial, so plain-language questions find items; on LongMemEval_S session recall_any@5 went from 0.102 to 0.970; question and function words never bring a partial hit on their own.

## [0.3.14]

### Added

- Pre-tool repeats unchanged laws by title after a full session delivery (`[hook] law_titles_on_repeat = true`); resets restore full bodies, real prompts silently skip served laws, and real pointers require `[hook] pointer_min_score` (default 0.7). Benchmarks are unchanged.
- Real prompt ranking adds configurable usage and recency bonuses and an unused-session penalty, preserving laws, eligibility, abstention and benchmarks; item explain reports the adjustments.
- `elo maintain` and its MCP catalog report possible law conflicts and old items delivered in five sessions without retained usage evidence; both are read-only, including with `--apply`.
- `elo map diff` now lists related active memory by path triggers, conservative file citations and exact distinctive symbols in backticks, with reasons, law-first ordering and read-only fallback when memory is unavailable.

## [0.3.13]

### Added

- The prompt hook summarizes long non-law bodies with a UTF-8-safe excerpt and an explicit context command (`[hook] full_max_bytes = 360`, zero disables); packing counts emitted bytes, shadow and explain show the excerpt, and validated opens count as usage while response evidence keeps the complete body.
- `elo maintain` reports active items that cite a code file gone from both the map and the disk (paths with a folder and an extension the map reads; read-only), also available as `stale_code` in the MCP maintenance catalog. Function names are not judged: the map cannot prove them gone.
- Identifier-aware recall splits camelCase/PascalCase, acronyms and digits in both indexed text and queries, with lower-weight parts and a v7 FTS rebuild; map `--contains` ignores case, underscores and hyphens while keeping exact names first. Hook trigger selection is unchanged.
- `elo add` warns on stderr about up to three active similar memories after saving, using one bounded FTS query and maintain’s Jaccard score; MCP `elo_add` adds a `similar` list while preserving its ID text.
- Add `elo gain [--since <unix|Nd>] [--json]`: counted local deliveries, bytes, pointer savings and usage, with explicit unmeasured history and bytes/4 approximate tokens.

## [0.3.12]

### Added

- `elo map sync` links Rust calls with rust-analyzer when it is installed (`rustup component add rust-analyzer`). After tree-sitter, it runs `rust-analyzer scip` once per outermost Cargo project, offline (`CARGO_NET_OFFLINE=true`, `RUSTUP_AUTO_INSTALL=0`, and on macOS inside `sandbox-exec` with the network denied; the `--version` probe too), in its own process group with a time limit (the whole group is stopped). It links only calls the map already recorded as unresolved, and only when the line leaves no doubt: rust-analyzer saw as many calls of that name there as the map did, every one with a certain target; nothing else on the line is spelled the same (closure, variable, macro, function used as a value); the target is the only function of that name on its own line; a symbol defined twice (the same path in the library and in a test crate) never links; and both files in the map are the very version rust-analyzer read. Method calls on values (`value.m()`), which tree-sitter never links, are now linked. On this project (88 Rust files): 2,661 of 2,686 calls rust-analyzer knows are linked (from 31.9%), none to a wrong target, in 10 to 20 s. The result is cached per project in the map, keyed by the disk content of its `.rs` files, `Cargo.toml` and `Cargo.lock`, the size and modification time of every other file in it (what `include!` may read; hidden folders included, except those of tools and caches; links followed), its `path` dependencies, Cargo configuration (the project's folders and Cargo's home) and toolchain files, and the build flags: an unchanged project reuses it with no run (0.2 s) for a day at most; any change runs it again, and then tree-sitter resolves the project's Rust files anew first, so no edge from an older run survives. A failed run is retried after an hour. Not tracked: other variables a build script reads and files in tool and cache folders (`.idea`, `.vscode`, `.cache`, `.venv`, ...); after changing those, `elo map sync --scip-fresh` (or `ELO_MAP_SCIP_FRESH=1`) runs rust-analyzer anyway. Without rust-analyzer, links of an earlier run are dropped. The hook stays tree-sitter only, so a file it re-resolves loses these edges until the next `elo map sync`. `ELO_MAP_SCIP=0` turns it off; `ELO_MAP_SCIP_TIMEOUT` sets the limit in seconds (default 300). Without rust-analyzer the sync works as before and says so. Limits: a crate the outer project does not include as a workspace member is not indexed; code generated into `target/` by a build script is not tracked; on Linux the network is cut only through Cargo's and rustup's offline settings; on Windows a timeout stops rust-analyzer but not the processes it started.

## [0.3.11]

### Added

- The code map indexes Rust: functions, methods of `impl` and `trait` blocks (declarations included), types, calls, `use` paths and `mod` declarations. Calls are linked only when the language makes the target certain, per cargo target: same-file functions, `use` (named or glob), existing module paths, and methods of a type defined once in the target; parameters and locals shadow functions, and `value.m()` is never linked. A structural change (top-level `mod` declarations, an item added, removed or renamed, a Rust file added or removed) re-resolves the package (the hook skips packages over 300 Rust files and marks them for the next sync; about 390 ms on an 86-file package); an edit to bodies or positions re-resolves the file and its callers (about 200 ms); a renamed package re-resolves on the next sync. Files no `mod` includes get no edges, and `impl` blocks in them are never targets. The map schema moves to v4, so older maps are rebuilt once. Known limits, by design (a call is left unlinked rather than linked wrongly): names bound inside a function or an inline module (`use`, types, nested modules, generics) only hide outer ones, they are not resolved; calls inside inline modules resolve only through `crate::`, `self` and `Self`; `#[path]` modules are not followed; a method of a trait implementation may be linked when another trait in scope supplies a same-named default method; comments inside the generic list of an `impl` are not understood; in a package over 300 Rust files the hook may leave an edge stale until the next `elo map sync`, which finishes it. The post-tool-use hook now refreshes the map for every language the map reads (it listed only JavaScript and TypeScript extensions).
- `elo map diff [--base REV] [--depth N] [--json]`: the functions, methods and types a git diff touches (changed, added or removed, untracked files included) and who calls them, read from the repository of the current folder; a linked worktree uses its main checkout's map. Entities are told apart by name, kind and container; renames read the base version under the old path; a pure insertion or deletion does not mark its neighbours; paths git must quote and unreadable files are reported. About 1.7 s on a 65-entity diff.

## [0.3.10]

### Fixed

- `elo map sync` no longer indexes hidden folders (except `.storybook`, `.vitepress`, `.vuepress`, `.docusaurus`, `.github`) or linked git worktrees (a `.git` file pointing into `.git/worktrees/`; submodules are still indexed), and the hook's one-file update skips them too. A skipped folder named with `--target` is recorded, walked by later full syncs and kept fresh by the hook. On a workspace with dozens of worktree copies the map went from 155,704 files and 14 GB (139,156 stale, 20 s per query) to 6,626 files and 1.2 GB (0.9 s per query, 2 min full sync).

## [0.3.9]

### Added

- Opening a pointer counts as usage. When the agent opens an item it was pointed to in the same session within the previous 20 events (`elo context <scope> --ids <id>` as the shell command itself, or the `elo_context` tool with the new `ids` list), and the tool's output shows the beginning of the item's text, the post-tool-use hook records it once per session and item. Text, comments, arguments of other commands, calls naming more than three ids and calls without output do not count, and an open never undoes an owner `elo bad` in an optional `item_access` table created on first use (the schema version does not change). It is a confirmation for agent-written candidates, so a held-back candidate can be confirmed while it is only a pointer. Real-use pointer lines now end with `--ids <ids>`, so the open is attributable; benchmark output is unchanged. `elo stats` shows `pointers opened N of M`.
- `elo maintain` reports items whose own text says they replace another one (by the id of an older item, or by quoting its title, id or at least 12 characters of its text, within 120 characters after "substitui", "replaces", "supersedes", "revoga" or "revokes" not denied by "não", "not", "never" or "nunca"; laws and rules with each other, other kinds only with their own kind, in compatible scopes) while the old one is still active, and, separately, items that say they amend another one ("ajusta", "corrige", "amends", "adjusts"). Laws and rules now also get similarity suggestions; for them the suggested command is `elo forget`, since they cannot be superseded. Nothing of this is applied by `--apply`. On the maintainer's store: 7 announced replacements (four laws among them) and 1 amendment.

## [0.3.8]

### Added

- Items written by an agent are candidates (`[workspace] candidate_sessions = 3`, `0` disables). A candidate goes in full while on trial. After 3 sessions in full without usage evidence (within `demote_unused_days`), or after an owner `elo bad`, it is only a pointer until it is confirmed in 3 sessions by automatic usage, an agent `used` report or an owner `elo good`; after a `bad`, only what comes later counts (usage from a later second, ratings recorded after it). A candidate held back only for disuse is tried again once its failed trials age out of the window; a contradicted one waits for the confirmations. The query reads usage through the per-item indexes. A touched trigger path still delivers it in full; laws and `--as-user` items are unaffected. `elo explain` shows the candidate state, and `elo stats` counts agent items, confirmed and held back. The hook runs one extra aggregate query per prompt (about 2 ms on a store with 31,000 deliveries).

## [0.3.7]

### Changed

- A name the user types all the time no longer makes a match specific on its own. The hook now keeps a count of the words in the user's real prompts (folded words and counts only, never prompt text; agent-runtime messages and code are left out) in an optional `prompt_words` table created on first use, so the schema version does not change. The first time, it counts the prompts already in the shadow log. Once at least 500 prompts are counted, a word found in 1.4% of them and in at least 10 ("Apple", "iPhone", "Android" in real use) needs a second keyword to promote a global item; project items are unchanged. A compound keyword is common when every part is. Counting is off while `[shadow] enabled = false`, runs in a write transaction (two hooks at once seed once and never lose a count), and the hook reads only the counts of words that are part of an item keyword. On 720 real prompts since 0.3.6, 9 noisy full deliveries went away and 5 came in, 4 of them relevant.
- `elo bench --replay` skips agent-runtime messages, as the hook does, and uses the replayed log for the word counts.

## [0.3.6]

### Changed

- Global decisions and rules can now be delivered in full. Their proximity weight capped them at about 0.58, below `full_min_score` (0.6), so they were only ever pointers and the abstention gate closed on almost every prompt outside a project. In real prompts a global item with a specific match now uses the same proximity as another project's item (0.5): two or more distinct keywords from the current prompt, or one single-word keyword that is rare among non-note items (normalized idf of at least 0.65, decisions included) and reads like a name: capitalised mid-sentence at least as often as in lower case across item titles and bodies outside code, or with a digit or hyphen. Function words never count. At most two global items per prompt are promoted this way, chosen by score before any layer is packed; the others keep their plain score. On 289 real prompts that the gate had cut, 28 now get a non-law item in full instead of 0. Hook latency is unchanged: the name check scans only the few rare words present in the prompt.
- Notes are no longer delivered from the prompt in real use, neither in full nor as pointers (0% measured use); a touched trigger path still delivers them, and `elo recall` and `elo context` still find them. The `+N notes (elo recall ...)` line is gone.
- Pointers in real use: at most three per prompt, and each item is pointed at most once per session (until a compaction or session start).
- The hook no longer prints the feedback request line (no reports in four days after 0.3.5). The `elo_feedback` MCP tool is unchanged; `[feedback] ask_every` is accepted but unused.
- Benchmark mode is unchanged.

## [0.3.5]

### Added

- Optional abstention gate, `[workspace] abstain_below` (default `0.0`, off). In real prompts, when the best non-law candidate triggered by the prompt scores below the threshold, the envelope keeps only laws and items whose trigger path the agent is touching; other full items, pointers and omission notices are dropped. Path-triggered items do not count towards the score, prompts without words (for example image-only) keep their project fallback, and file-triggered delivery before a tool call is unchanged. `elo stats` shows the abstention rate when the gate is on.

### Changed

- The shadow log uses the same score and threshold as the gate (`abstain_below` when set, otherwise `shadow.abstain_min_score`) and records whether the gate actually abstained, so `elo shadow calibrate` predicts exactly what the gate will do. The previous small-gap heuristic was removed.
- The feedback request line lists only items delivered in full that are not laws (at most five, most recent first), names the exact tool and states it is a single optional call.

## [0.3.4]

### Changed

- Stricter full delivery for non-law items: a note, decision, rule or pitfall goes in full only with a score of at least `full_min_score` (default 0.6) or when the agent is touching one of its trigger paths; otherwise it is a pointer. Notes and decisions also need two distinct keywords from the current prompt; history or a single generic keyword can only suggest a pointer. Laws are unchanged. In real use this cut full non-law deliveries by about four fifths. On the bundled fixture, required full recall moved from 21.8% to 21.0% and session recall from 87.3% to 83.9% (all splits); reachable recall stays at 100% and precision is unchanged. Raise or lower `full_min_score` to trade recall for noise.
- Automatic usage now records why each item was delivered (`via`: `prompt` or `path`). Touching a trigger path counts as evidence only for prompt deliveries; for path deliveries the touch caused the delivery itself, so it would be circular. Path deliveries are not counted towards unused demotion. `elo stats` notes this when the period contains path deliveries.
- The usage meter accepts numbers only as reinforcement of other evidence and counts shorter distinctive terms.
- `elo doctor` warns about a nested data directory.
- Store schema 6 (migrated automatically from 5, with a backup; existing deliveries are recorded as `prompt`).

## [0.3.3]

### Fixed

- Resolve database-using CLI commands and hooks from the nearest ancestor with a `.elo/elo.db` file, skipping incomplete `.elo` directories; setup, update, bench, and hook dispatch do not require a CLI root. Only init creates the main store.
- Preserve existing-store migrations and keep hooks silent when the database is missing.
- Warn about nested ELO databases that hide workspace laws, up to three directory levels below the root; skip unreadable entries, symlinks, and generated directories.
- Initialize new stores under the migration lock using the connection that creates the database.
- Restore both init and explicit-root guidance when MCP cannot find a root.

## [0.3.2]

### Changed

- Real prompts demote unused decisions, rules, and notes to pointers after six events with full deliveries within 14 days, configurable through `demote_unused_min` and `demote_unused_days`. Automatic usage or a `used` report prevents demotion; laws are exempt, and the rolling window allows retries. Statistics and explanations show the reasons; benchmarks preserve the previous policy.
- Recent notes and decisions no longer arrive in full on a single common word: they require a specific word (a digit or eight characters) or two keywords.
- `elo shadow calibrate` replaces owner ratings with the `agent ignored` proportion among reports tied to items delivered in the same event, showing `n/a` when no reports exist.
- A file being touched keeps its items in full even when they are demoted for disuse.
- An optional index keeps the disuse lookup fast (about 34 ms p95 with 22,000 deliveries); it is created on open when missing, and the schema stays at version 5, so older builds keep working on the same store.

## [0.3.1]

### Fixed

- `elo_maintain_propose` and `elo maintain review` now validate paths with the same rule used at delivery: a trailing `*` is a prefix of the whole relative path (`dir/*` matches files in any subfolder), anything else is an exact file. Directory globs were rejected in 0.3.0 even when files existed. `**` and `*` in the middle are refused with a clear message; files must be regular files inside the root (no symlink escape), and the search skips `node_modules`, `.git`, `target` and `dist`.

## [0.3.0]

### Added

- Shadow abstention telemetry: on each prompt the selector records, without changing what is delivered, whether it would have stayed silent (top score, gap, matched words). Stored locally in `.elo/shadow/selector.jsonl` without prompt text or titles, rotated at 5 MB. `elo stats` shows the would-abstain rate and `elo shadow calibrate` compares score bands with observed usage and owner feedback, so the threshold can be chosen from data before any gate is enabled.
- Agent self-report, in shadow mode: every `[feedback] ask_every` prompts (default 5, `0` disables) the envelope asks the agent to call the new MCP tool `elo_feedback` with the ids it used or ignored. Only ids actually delivered in the same session within the last 40 events are accepted; reports are stored apart from the owner's `good`/`bad`, cross-checked against objective usage signals (`corroborated` / `contradicted` in `elo stats`) and do not change selection.
- Agent-proposed maintenance: MCP tools `elo_maintain_catalog` (compact catalog, 30 items per page, prioritising always-on, never-delivered and never-used items) and `elo_maintain_propose` (`set_paths`, `drop_always`, `set_scope`, `merge`). Every operation is validated before it is accepted (globs relative to the root, matching real files, no symlink escape; known scopes; merges only within the same kind and scope and never for laws) and stored as a pending proposal. Nothing is applied until `elo maintain review --apply <ids>` or `--apply-nonlaw`; laws need an explicit id. Proposals are revalidated and applied atomically, and only triggers or scope change, never titles or bodies. An idle-cycle invitation appears at session start after 24 hours and five sessions (`[maintain] auto_invite`).
- `elo stats` reports pointers per event (p50/p95) and the share of repeated pointers.

### Changed

- Much less noise per prompt in live mode: a law already delivered in the session is no longer repeated as a reminder (it returns in full after compaction), an item already delivered in full is not pointed again, a pointer is not repeated within 20 events unless the current prompt matches two of its keywords, and at most 8 pointers are sent per event, the rest summarised in one short line. Measured on real use: pointers per prompt went from 13/40 (p50/p95) to 1/4 and the median envelope from 1,096 to 275 bytes. Benchmark mode is unchanged.
- Store schema 5 (migrated automatically from 4, with a backup).
- The hook latency test runs in its own test binary.

## [0.2.0]

### Added

- `elo update [--check] [--version <VERSION>]` for manual, network-free-by-default self-updates. Uses the system `curl` to download release assets, verifies SHA-256 checksums, and atomically replaces the running binary while keeping the previous one as `<binary>.old`.
- Prebuilt release binaries for `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`, packaged as `elo-<version>-<target>.tar.gz` with a `SHA256SUMS` file and attested build provenance.
- Pointer limits, response-based usage signals, conversation subject matching, project-image association, rare-word handling and recent-decision recall in context selection.
- `ELO_REPLAY_DUMP` support for replay benchmark output.

### Changed

- Renamed CLI flags to English: `--step`, `--keywords`, `--apply`, `--scope`, `--format`, `--project`, `--output`. The old Portuguese names remain hidden aliases. The `elo setup` tool stays a positional argument (`elo setup <TOOL>`).
- Renamed `windsurf-legado` export format to `windsurf-legacy` with `windsurf-legado` as a hidden alias.
- Enforced Claude/Codex denials exit with code 2 and explain the decision on stderr; shadow guards remain silent.

## [0.1.0]

### Added

- Local Rust CLI with SQLite storage, workspace initialization, project/worktree discovery and configuration diagnostics.
- Memory items (`law`, `rule`, `decision`, `note`, `pitfall`) with scopes, keyword/path triggers, search, JSONL import, supersession, expiration and archival.
- User-origin requirements and size/budget validation for laws.
- Context selection with scores, byte budgets, layer quotas, session deduplication, pointers and separate limits for notes and decisions.
- Claude Code hooks for `UserPromptSubmit`, `SessionStart`, `PreToolUse` and `PostToolUse`, with live and shadow modes.
- Configurable tool guards with shadow logging and enforced `ask`/`deny` decisions, plus file-anchored context before tool calls.
- Local delivery statistics, manual feedback and automatic usage evidence from tool inputs.
- Incremental tree-sitter code map for JavaScript/TypeScript, including JSX/TSX, with entities, imports, calls, rendering, callbacks and re-exports.
- Caller, callee, importer and transitive impact queries with unresolved references and staleness reporting.
- Project/task board with milestones, dependencies, deferred work, conversation handoffs and session-start summaries.
- Reusable recipes stored as triggered notes.
- Maintenance plans and backup-before-apply consolidation, expiration updates and automatic usage cleanup; manual-review suggestions for similar memories and duplicate laws.
- Labelled context-selection benchmark and read-only local log replay with aggregate reports.
- English and Brazilian Portuguese documentation with installation, hook configuration and command examples.
