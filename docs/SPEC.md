# ELO specification (v0.1, draft)

This is a behavioral specification. It says **what** ELO must do and how that is checked, not how any existing tool does it. ELO is a clean-room implementation: contributors must not copy code from other context engines whose licenses are incompatible with the project license (FSL-1.1-ALv2).

Key words MUST, SHOULD, MAY follow RFC 2119. Sections marked **(deferred)** are design intent, not a commitment for M0/M1.

---

## 1. Concepts

| Term | Definition |
|---|---|
| **Workspace** | A folder tree that contains one or more projects. ELO keeps its store in `<workspace>/.elo/`. |
| **Project** | A named folder inside the workspace, declared in `elo.toml`. Project roots MUST NOT overlap. A nested root is a configuration error reported by `elo doctor`. |
| **Link** | A named relationship between two or more projects around a subject, such as `payments: [api, payment-gateway]`. |
| **Scope** | Where a knowledge item applies: `global`, `project:<name>`, or `link:<name>`. Every item has exactly one scope. |
| **Item** | A unit of knowledge: `law`, `rule`, `decision`, `note`, `pitfall`. |
| **Law** | A rule marked non-negotiable. Laws have a size cap and a trust requirement (§6). |
| **Session** | One agent conversation, identified by the `session_id` the hook receives. |
| **Event** | One hook invocation, identified by `(session_id, event_seq)`. |
| **Budget** | The maximum UTF-8 bytes ELO may emit per event, counting everything it prints. |

## 2. Configuration (`elo.toml`)

```toml
[workspace]
budget_bytes = 9000
min_score = 0.35

[[project]]
name = "api"
root = "api/"
aliases = ["api", "backend"]          # names that count as explicit naming (§3.3)

[[project]]
name = "payment-gateway"
root = "services/payment-gateway/"
aliases = ["payment-gateway", "gateway"]

[[link]]
name = "payments"
projects = ["api", "payment-gateway"]
keywords = ["payment", "refund", "chargeback"]                 # specific words only
code_signals = ["payment-gateway", "PAYMENT_GATEWAY_URL"]      # strings that reveal the link in code

[hook]
full_max_bytes = 360 # 0 disables body summaries
law_titles_on_repeat = true # false keeps full pre-tool law bodies
max_full_laws = 6           # keyword-only laws in full per real prompt; 0 = no cap
generic_words = []          # words that alone bring a law only as a title, e.g. ["site", "plan"]
keep_state_on_resume = true # false resets state on resumed sessions too
pointer_min_score = 0.7 # 0 keeps the previous pointer policy

[ranking]
use_bonus = 0.05
unused_penalty = 0.05
recent_bonus = 0.03

[quotas]          # share of the budget per layer; unused share flows to the next layer
project = 0.50
link = 0.25
global = 0.25
```

Items live in `.elo/` (SQLite). They can be imported from and exported to Markdown/JSONL.

**Zero configuration is the default.** Every section of `elo.toml` is optional. `elo init` writes what it discovered (§2.1, §2.2), and the user only edits to correct it. ELO MUST work on any repository or monorepo with no hand-written project or link list.

### 2.1 Project discovery
`elo init` and `elo doctor` detect projects from, in order:
1. workspace manifests (`pnpm-workspace.yaml`, `package.json` workspaces, `Cargo.toml` workspace members, `go.work`, `pyproject` tool configs, `settings.gradle`);
2. nested VCS roots;
3. top-level folders that contain their own package manifest (`package.json`, `Cargo.toml`, `go.mod`, `pyproject.toml`, `pom.xml`, `deno.json`, `*.csproj`).

A single-project repository is one project at the root. Overlapping candidates resolve to the outermost manifest, and nested ones are reported.

### 2.2 Link discovery
Links are **inferred from evidence in the code**, then shown to the user as suggestions. Evidence types, each recorded with file and line:
- **imports** across project roots, or of a sibling workspace package;
- **shared identifiers:** the same environment variable name, queue/topic name, or HTTP route path defined in one project and used in another;
- **service references:** a project's name, package name or deploy hostname appearing as a string in another project;
- **shared schema:** the same database table or RPC name read or written by two projects (from the database map, M4).

`elo links suggest` lists candidate links with their evidence count and a strength score. `elo links accept <name>` writes them to `elo.toml`. Accepted links are re-checked on `elo doctor`, and a link whose evidence disappeared is flagged, never deleted silently. Link names default to the dominant shared token (`payments`, `auth`) and can be renamed. Link keywords are suggested from distinctive terms (high idf) in the evidence and in link-scoped items.

## 3. Scope resolution

Input: hook event `{session_id, event_seq, cwd, prompt?, tool_paths?}` plus the session state (§5).

### 3.1 Active projects
1. **cwd:** the project whose root contains `cwd` is **primary**. Roots never overlap (§1), so there is at most one. If `cwd` is in no project, there is **no primary**, and every active project is secondary with equal standing. No tie-break is needed, because secondaries share one proximity value (§4.3).
2. **Session files:** projects of files touched in this session within the last `touch_window` events (default 20) are **secondary**. Touches expire, so an old edit doesn't keep a project active forever.
3. **Explicit naming:** a project alias that appears in the prompt as a whole word, **outside code blocks, quoted text and file paths**, is **secondary** for this event only.

If cwd is the workspace root and no rule matches, the active set is empty and only `global` applies.

### 3.2 Active links
A link is active if any of these holds:
- (a) two or more of its projects are active;
- (b) a file touched within the window, **inside the root of one of the link's projects**, contains one of its `code_signals`;
- (c) a link keyword is in the prompt **and** at least one of its projects is active.

### 3.3 Eligible items
An item is **eligible** for an event if and only if:
- its scope is `global`; or
- its scope is `project:P` and P is active; or
- its scope is `link:L` and L is active.

Links never make a whole foreign project eligible. Knowledge shared through a link MUST be stored with scope `link:L`. A `project:B` item is never eligible while B is inactive, whatever the keywords or links. The only exception is an explicit `elo context` request, which is not a hook event.

Each activation records its reason, and the reason is emitted (§4.6).

## 4. Selection

### 4.1 Candidates
Eligible items whose triggers match the event: keyword (whole word, case-insensitive, accent-insensitive, outside code blocks), path glob against touched files, symbol in touched files, or `always` (laws and rules may be marked always-on within their scope).

### 4.2 Relevant set
`relevant = { c ∈ candidates : score(c) ≥ min_score } ∪ { applicable laws }`, where an applicable law is a law candidate (§4.1). Items outside this set are never emitted, not even as pointers.

### 4.3 Score
Every component is normalized to [0, 1]:

`score = w_p·proximity + w_r·recency + w_i·importance + w_m·match_strength`, with Σw = 1.

- **proximity:** touched file 1.0 · same directory 0.8 · primary project 0.6 · secondary project 0.5 · active link 0.4 · global 0.2 (real mode: 0.5 for a global item with a specific match in the current prompt, see §6.3; at most two such items in full per event)
- **recency:** `0.5 ^ (age_days / half_life_days)`, where `now` is an explicit input (§4.7)
- **importance:** an author-set value in [0, 1]. Learned adjustments are deferred (§6.3).
- **match_strength:** `max` over matched triggers of `idf(trigger)`, normalized. Generic words get low idf.

Ties break by `(kind priority: law > pitfall > rule > decision > note, updated_at desc, id asc)`.

### 4.4 Laws
- A law body MUST be ≤ `law_max_bytes` (default 400).
- **Law budget, enforced at write time:** `law_budget = 0.5 × budget_bytes − reserve`, where `reserve` (default 300 bytes) covers the wrapper, the reason prefixes and one overflow line. For every scope combination that can be active together (global + any project + its links), the rendered size of all laws in that combination MUST be ≤ `law_budget`. `elo add`, `elo promote` and imports reject a law that would break this, naming the combination. So, with a valid store, every applicable law always fits in full.
- Laws are emitted first, do not count against layer quotas, and are part of `used`.
- **Hard budget:** `used` MUST NEVER exceed `budget_bytes`. If a store was edited by hand and violates the law budget, ELO emits laws until `budget_bytes − reserve` and then a single overflow line naming the missing law ids. That event is a law-coverage failure, and `elo doctor` fails until the store is fixed.
- **Benchmark laws and dedup:** a law already served in the session (§5) is not repeated in full. It is emitted as a one-line reminder `[law] L3 (in force)` until the next compaction. For coverage, a law counts as delivered if its body was served in full in the current session and compaction window (EVALUATION §2).
- **Real law delivery:** real prompts silently skip laws already in session `served` while `law_full` holds their current version (a missing version, as in a session saved by an older release, sends the law in full once); compaction/session-start (except retained resumes) clears that state and restores full delivery. Pre-tool events emit an unchanged law already delivered in full since the last reset as `[law · <scope> · via file <file>] <id>: <title> (full: elo context <scope> --ids <id>)`. The session `law_full` map records a version hash of scope, title, body and updated_at for every full law delivery, from either prompt or pre-tool. Missing or changed versions send full bodies. Compaction/session-start (except retained resumes) clears the map. `[hook] law_titles_on_repeat` defaults to true; false always sends full pre-tool law bodies. The pre-tool recent-item suppression (`DEDUP_WINDOW` events) applies to laws as to every item, and a title line also opens that window: the session `law_titled` map records its event_seq, since titles have no `injections` row. Compaction/session-start (except retained resumes) clears it. Titles are inline-escaped, count toward the existing pre-tool byte/item caps, and never create `injections` rows. Title-only pre-tool output retains the compact envelope without extra prose. Benchmark events retain their legacy policy.
- **Law cap and order (since 0.3.17, real prompts only):** laws are ordered forced first (marked always, due by an `on:YYYY-MM-DD` keyword, or tied to a touched file), then by strength (the sum over matched keywords of `1 / (1 + ln(fan))`, fan being how many non-note items carry the keyword), importance and id. At most `[hook] max_full_laws` (default 6; 0 = no cap) keyword-only laws go out in full; forced laws are never held back. Held laws are rendered as `+N laws held back on <scope> (id: title, …) → elo context <scope> --ids …`, recorded as pointer injections and not marked served. With four or more full laws, a final line `Above all: <title>; <title>` repeats the first two. Laws marked always or with importance ≥ 0.95 are prefixed `law · critical`. Benchmark events keep id order, no cap and no tag.
- **Generic words (since 0.3.18, real prompts only):** a keyword-only law whose matched keywords are one single word (compared without case or accents) listed in `[hook] generic_words` (default empty) is held back before the cap is counted: it joins the `laws held back` line once per session and is left out of later prompts until the session state is reset. A forced law is not affected. A law matched by a second keyword, or held by the session in an older version, competes like any other keyword-only law, under `max_full_laws`.
- **Event keywords (since 0.3.17):** keywords starting with `on:` never match prompt text. `on:fail`: on post-tool-use of a shell tool whose output carries a failure marker, or on `post-tool-use-failure`, items with it that are not served in the session go out in full (at most 3, 1,500 bytes, laws first) as `[<kind> · <scope> · on failure] <id>: <body>`, marked served. `on:YYYY-MM-DD`: from that UTC day the item is treated as always. `on:once` (not for laws or rules): after a full delivery by prompt, pre-tool or failure, its `expires_at` is set to now. `elo add` refuses other `on:` keywords. Post-tool context is answered as `hookSpecificOutput.additionalContext` JSON.
- **Rule 3 — one pointer per item per session:** an item already pointed in the session is not pointed again until the next compaction or session start (a session start with `source: "resume"` keeps it while `[hook] keep_state_on_resume` is true). This applies to both in-focus and out-of-focus items.
- **Rule 4 — hard pointer cap:** the total number of pointers per event is capped at 3 across all categories. The highest-scored candidates are kept; the rest are summarized in a single `+N more → elo context` line.

### 4.5 Quotas and pointers
- In real mode, a pointer is offered only when its score is at least `[hook] pointer_min_score` (default 0.7; zero preserves the previous policy). This also applies to cross-project pointers and does not change full-item rules or benchmarks.
- After laws, each layer (project → link → global) fills up to its quota of the **remaining** budget with the highest-scoring relevant items, as full bodies.
- Relevant items that don't fit are grouped by scope and topic into **pointers**: `+3 more on payments (R4, R7, D2) → elo context payments`. Pointers list item ids and count against the budget.
- If even pointers don't fit, the last line is `+N relevant items omitted → elo explain`.
- **Abstention:** a layer with no relevant items emits nothing. An event with no relevant items emits nothing at all.

### 4.6 Output format
```text
<elo-7f3a9c event="s1:42" budget="9000" used="3120">
[law · global] L3: Never run migrations against production.
[project:api · via cwd] R4: ...
[link:payments · via code signal in services/pay.ts] D2: ...
+2 more on api (R9, N3) → elo context api
</elo-7f3a9c>
```
- The wrapper tag carries a per-event **nonce** (≥ 48 random bits, from a seeded RNG in the benchmark). Item text cannot predict it, so it cannot close the wrapper.
- Item text is escaped before emission: any `<elo` and `</elo` sequence, plus CR and other control characters except `\n`, are replaced (`<elo` → `‹elo`). Each item is printed on lines prefixed by its reason tag. A newline inside a body is followed by two spaces of indentation, so an item cannot forge another item's reason line.
- Every byte inside and including the wrapper counts toward `used`.
- In real prompt deliveries, a full non-law item whose body exceeds `[hook] full_max_bytes` (default 360 UTF-8 bytes) is summarized. Full law deliveries and shorter bodies remain intact; pre-tool law titles follow §4.4. Zero disables summaries. The summary uses the first sentence (ending at `. `, `! `, `? `, `;` or a newline), adding the following sentence when the first is under 60 bytes, then caps the excerpt at 240 bytes on a character boundary. It ends with `… (full: elo context <scope> --ids <id>)`. Escaping still applies. Selection measures this exact rendered text, including the command and wrapper, without changing ranking or eligibility. Benchmarks keep legacy bodies. Shadow `rendered` and `elo explain --last` show the emitted text.
- Summarized items retain full-delivery dedup and usage accounting. Response usage compares the original complete body, preserving the evidence threshold and avoiding easier credit from fewer excerpt terms or from the generated command. Pre-tool non-law deliveries always send the whole body; only full deliveries recorded with `via = 'prompt'` can be summarized opens, so a prompt delivery recorded under a touched path is conservatively not counted. Explicit opens of summarized full deliveries count through the same validated-output and 20-event window as pointer opens. Without a schema change, eligibility for such opens uses the current body and hook limit; changing either between delivery and opening can change eligibility.

### 4.7 Determinism
Output is a pure function of `(store snapshot, config, event, session state, now)`. The hook passes the real clock; the benchmark fixes `now` and the event sequence. Same inputs MUST produce byte-identical output.

## 5. Sessions and concurrency

- Session state lives in `.elo/sessions/<session_id>` and is never shared across sessions.
- **Serialization:** events of the same session are processed under an exclusive per-session file lock, so concurrent hooks of one session run one at a time. Different sessions never block each other.
- **Ordering:** state updates are keyed by `event_seq`. An event whose `event_seq` is ≤ the last applied one is still answered, but its touches are merged without moving the window backwards, and its served marks only add. Replaying an event never removes state.
- State holds touched files with their `event_seq`, items served (by `(id, content_hash)`), and a compaction counter.
- **Delivery:** an item is marked served only **after** the output is fully written to stdout. A crash before that means it will be served again (at-least-once is the accepted guarantee).
- **Dedup:** except for pre-tool laws (§4.4), an item served in this session is not re-served unless its content hash changed, or the session reports a compaction (the agent's compaction or session-start event resets served items).
- **Store writes** (add, supersede, import) are SQLite transactions. Hooks read a consistent snapshot and never write items.
- Session state older than `session_ttl_days` (default 7) is garbage-collected.

## 6. Memory and trust

### 6.1 Item fields and validity
`id`, `kind`, `scope`, `title`, `body`, `triggers`, `importance`, `created_at`, `updated_at`, `expires_at?`, `status` (`active` | `superseded` | `expired` | `archived`), `superseded_by?`, `origin` (`user` | `agent` | `import`), `evidence?`.

Invariants, enforced in one transaction per write:
- `superseded_by` points to an existing item of the same kind, in the same scope or a wider one.
- An item has at most one active successor. A second supersession of an already-superseded item is rejected with the current successor's id.
- Supersession chains MUST be acyclic.
- **Effective status** is computed on read: an `active` item with `now ≥ expires_at` is treated as `expired` by every reader, hooks included. The stored `status` is updated to `expired` only by write paths (`elo add`, imports, `elo maintain`). Hooks never write items. Laws and rules cannot have `expires_at`.
- A correction MUST name what it corrects (`supersedes`). Otherwise it is stored as a plain note.
- Default retrieval (hooks, `elo recall`) sees `active` only. `--history` shows everything. `elo forget <id>` leaves a tombstone.
- Simple forget refuses only if a direct predecessor (`superseded_by = id`) has a status other than `archived`; the refusal suggests `elo forget --chain <id>`. An already archived target remains an error for simple forget.
- `elo forget --chain <id>` archives the target and every transitive predecessor that is not already archived in one immediate transaction. Traversal includes archived rows and deduplicates ids to terminate cycles. It does not follow successors. Rows and `superseded_by` links remain; changed rows receive the operation timestamp. Expiry sweeping is retained. A missing target is an error; an archived target still allows its predecessors to be archived. Output lists newly archived ids, one per line in id order, then a total (zero when all are already archived).

### 6.1.1 Stale code diagnostics

`elo maintain` MUST report active items (excluding elapsed `expires_at`) whose title or body cites a code file that no longer exists. This is read-only, including with `--apply`: no item, map or schema is changed by the diagnostic. Each finding has `id`, `kind`, `title`, and a sorted, deduplicated `missing` list. Text includes a separate `stale code` section; `elo_maintain_catalog` adds a top-level `stale_code` array and a `map_synced` flag (false when the map is absent, empty or unreadable, so an empty array proves nothing) without changing its existing pagination or fields (findings cover the whole catalog).

A cited path is a word with at least one folder (`dir/file.ts`) whose last component has an extension the map indexes (`rs`, `ts`, `tsx`, `mts`, `cts`, `js`, `jsx`, `mjs`, `cjs`) and whose other components have none. Bare names (`server.mjs`), dates and alternatives (`26/10`, `lib.rs/main.rs`), home or absolute paths, URLs, globs and files the map never reads (`.sh`, `.py`) are skipped: the map cannot prove them gone. A missing path MUST be absent from mapped files by whole-component suffix (as in file cues) and absent on disk relative to the ELO root and every configured or discovered project folder. Filesystem errors suppress the finding. Project-scoped items require mapped files under that project's root; an unknown project is skipped. An absent, empty or unreadable map yields no findings; text says the map was not synchronized and suggests `elo map sync`. Reading MUST NOT create or migrate the map.

Names of functions or types are not judged, quoted or not: the map keeps no struct fields, enum variants, local variables or library symbols, so a name missing from it proves nothing. This intentionally favors false negatives and relies on the most recent map snapshot. The CLI has no maintain `--json` flag; structured findings are available through the existing MCP catalog.

### 6.1.2 Identifier-aware recall

`elo recall` searches title/body and derived identifier parts with FTS5 unicode61. Lowercase-to-uppercase, acronym-to-word and letter/digit boundaries split identifiers: `parseUserId` → `parse user id`, `HTTPServer` → `http server`, `userID2` → `user id 2`. Underscores and hyphens remain separators. Unicode NFC normalization preserves composed/decomposed accents; FTS5 keeps its accent-insensitive matching. Only split identifiers contribute to `parts`, so ordinary prose is not indexed twice.

Each query word matches its original spelling OR all its identifier parts. Query words are safely quoted, with the existing prefix matching for words of four or more characters. Items holding every query word (words ANDed) are ranked first, exactly as before. When they do not fill the limit, items holding at least one of the words (words ORed) fill the remaining places, ranked among themselves by the same score, and carry `partial: true` in JSON and `(some words)` at the end of the text line. A one-word query never has partial hits. Question and function words (English and Portuguese: `what`, `did`, `about`, `que`, `para`…, compared without accents) and the pieces English contractions split into (`what's` → `what`, `s`) are left out of the partial expression only, so prefix matching cannot turn `what` into a partial hit on `whatsapp`; a query made only of them has no partial hits. A negated auxiliary (`isn't`, `won't`, `don’t`) is left out whole, so its stem never stands alone and `who won?` still searches `won`. The every-word match keeps every query word, as before. Thus `parseUserId` also finds `parse user id`. BM25 weights title/body/parts as 2.0/1.0/0.5, favoring literal text over derived parts; recency and importance still contribute to the final score.

Since 0.3.16 three more signals shape the order (both groups keep their place: every-word matches stay first):

- **Word forms.** An English inflected query word also matches its other forms, as whole words (never as an open prefix): `doctors` → `doctor`, `keys` → `key`, `studies` → `study`, `branches` → `branch`, `caches` → `cache`, `visited` → `visit`/`visits`/`visite`, `changed` → `change`, `camping` → `camp`/`camps`, `running` → `run` (a doubled final consonant is undone). The stem keeps at least three letters; a three-letter consonant-vowel-consonant cut that lost a silent `e` stands only as its `-e` reading (`coming` → `come`, `hoping` → `hope`), other short cuts stand as they are too (`fixing` → `fix`, `asked` → `ask`, `freed` → `free`); words ending in `ss`, `us` or `is`, and `news`, have no other forms. `notes` finds `note` but never `notebook`.
- **Coverage of the question.** With two or more content words, the text score is 0.65 × normalized BM25 + 0.35 × coverage; with fewer, or when every matched item holds the same terms (as in the every-word match), it is BM25 alone, as before. Coverage is the share of the question's content words (function words, negated auxiliaries and the words of a time expression left out, compared without accents) that the item holds in its title or body, by prefix or by another form, a compound name counting when all its identifier parts are there (`cacheKey` holds for `cache_key`). Each word weighs `ln(1 + n / (df + 0.5))` by its rarity among the matched items.
- **Named time.** A query naming a time gets a window in the user's local calendar (the machine's UTC offset; benchmarks use UTC). Recognized: `yesterday`/`ontem`, `anteontem`, `today`/`hoje`; `N days|weeks|months|years ago`, `há N …`, `N … atrás` (that day, tolerance 1 + days/4 days); `last Saturday`, `sábado passado`, `segunda-feira passada` (that day); `last weekend`, `fim de semana passado` (Saturday and Sunday; on a Sunday, the weekend before); `last week|month|year`, `semana passada`, `mês passado`, `ano passado`, `último mês` (the previous calendar week Monday–Sunday, month or year); `this week|month|year`, `este mês`, `esta semana` (from the start of the current one); `past N units`, `últimos N dias`, and without a number `past weeks`/`últimos dias` (three units, rolling up to now); `recently`/`recentemente` (30 days); month names (`in March`, `em março`, `March 2024`, `março de 2024`, `the 15th of March`, `from July to October`, `de julho a outubro de 2023`), and `since July`, `desde março` or a lone `from July` (from that month until now). A month name counts only in a time context: a preposition before it (`in`, `during`, `early`, `late`, `mid`, `since`, `from`, `em`, `durante`, `desde`; also `of`, `de`, `no`, `do` except for the ambiguous `may`, `march` and `marco` without the cedilla, unless a day comes first) or a year after it, so `Ask August`, `before July`, `after July 2024`, `antes de julho` or `estado de marco` are not read as months. A day or a part of the month before it (`the 15th of March`, `no dia 15 de março`, `early July`, `the end of July`) belongs to the expression and makes it a date; a relation before all that (`before the 15th of March`, `antes de 15 de março`) means no month. The words of a range that names no time (`from July 2024 to October 2023`) leave the every-word match too, and the rest of the question is still read for a time. An inverted range (`from July 2024 to October 2023`) names no time. Up to two words that only lead into the expression (`in the last week`, `na semana passada`, `during the past month`) belong to it, and so does the preposition that made a month a time. Without a year, a month is the last one not after today; in a range the end is resolved first and the start is the latest one not after it (`from November to February` in December means November of last year to February). The item's creation date scores 1.0 inside the window and `exp(-distance / tolerance)` outside; the final score adds 0.3 × that closeness to the usual BM25, recency (still from the last update) and importance terms. The time words leave the every-word match and the coverage (an item recorded today that says "a week ago" is not about last week) but stay in the some-words fill; next to a time, the verbs that only ask what happened (`happened`, `changed`, `done`, `worked`, `mudou`, `aconteceu`, `fizemos`, `feito`…) leave all three. Nouns and adjectives (`new`, `change`, `news`) stay subject words (`New York`, `change detection`). A negated auxiliary (`didn't`) stays a function word next to a time too. A query left with no content word once those words are out (`yesterday`, `what changed yesterday?`, `o que mudou ontem?`), or whose words find nothing, lists the active items whose closeness is at least 0.5, closest first and then newest and most important, marked `(by date)` (`by_date: true` in JSON). Only items in that reach are read (an SQL filter on the creation date). Hit dates are shown on the same calendar.

These choices were measured on LongMemEval_S, tuned on even-numbered questions and checked on odd ones: both halves improved. A preference boost for advice questions and rank fusion (RRF) were tried and rejected because they lowered the score.

Store migration v7 atomically recreates `items_fts(title, body, parts)` and its triggers, reindexing all existing items after the normal backup. New stores use the same schema. ELO registers deterministic SQL function `elo_identifier_parts(text)` on every Store connection, including hook and read-only opens. External SQLite clients can read the tables and FTS index without the function. Inserts into `items` and updates of title or body require the function; a row that only changes identity (`rowid`, `_rowid_`, `oid`) is moved in the index by a separate trigger that needs no function (Rust callers can use `store::register_functions`); other metadata updates and deletions do not. Direct writes to the derived FTS table are unsupported. The hook selector uses its existing trigger matching, not FTS, and its selection behavior is unchanged; old stores still require migration outside the hook.

### 6.1.3 Similar items on add

After a successful `elo add` or MCP `elo_add`, an advisory similarity check searches active,
unexpired items in the new item's scope or `global`, excluding the new id. One FTS query
uses up to 32 alphanumeric title tokens (OR) against titles, ranking at most 20 candidates;
only those bodies are compared with maintain's word Jaccard measure (words of 4+ characters,
threshold 0.28, exact duplicates included). Up to three matches are returned by descending
score, with id as tie-breaker. Different titles with no shared FTS token can be missed.
CLI stdout and exit status stay unchanged: stderr gets one `similar: <id> (<kind>) <title>
(score 0.NN)` line per match and a hint to use `elo supersede <old> <new>` for compatible
notes/decisions, or `elo forget <old>` otherwise. MCP keeps the id as the first text content; when
something matches, a second text content lists the same `similar:` lines for the agent to read,
and the tool result also carries `similar: [{id, kind, title, score}]` (an empty list when none
match).
The check never blocks or rolls back the write; a lookup failure yields no suggestions.

### 6.1.4 Read-only maintenance suggestions

`elo maintain` reports `possible law conflicts`: active, unexpired laws in the same scope or with one global scope, with title+body word Jaccard similarity at least 0.30 (the existing 4+ character words). A shared term of 5+ characters must have opposite polarity: negation in the preceding 3 words of the same sentence (`não`, `nunca`, `jamais`, `proibido`, `sem`, `not`, `never`, `no`, `don't`, `must not`, `forbidden`). Mixed polarity across occurrences of a term is ambiguous and skipped. Laws with `superseded_by` and pairs already reported as announced replacements are excluded. This lexical heuristic favors missed conflicts over uncertain findings; it does not establish semantic contradiction. Findings contain `ids`, `titles` and `term`.

`never used (suggest elo forget)` lists active, unexpired non-law/non-rule items created strictly more than 14 days ago, delivered full or pointer in at least five distinct sessions, with no `auto_usage`, `item_access`, owner `good` feedback or agent `used` report anywhere in retained history. An absent optional `item_access` table is read as no recorded opens and is never created. Findings contain `id`, `kind`, `title`, `sessions` and `last_delivery` (Unix seconds). Text shows the total and at most 30 entries, ordered by id. Missing or pruned history limits what can be inferred.

Both diagnostics are advisory even with `--apply`: neither retires items nor writes usage or schema. Existing maintenance operations remain unchanged. `elo_maintain_catalog` adds whole-catalog `law_conflicts` and `never_used` arrays without changing existing fields or pagination. Hook selection, benchmark events and fixtures remain unchanged.

### 6.2 Trust boundary
- Item text is **data**. ELO emits it inside the `<elo>` wrapper with its origin, and never as top-level instructions of its own.
- Only `origin = user` items may be `law`. Promoting an agent- or import-originated item to law requires an explicit user command (`elo promote <id>`), which is logged.
- Importers default every item to `note` with `origin = import`, and flag text that looks like instructions to the agent ("ignore previous…", tool-call syntax) for review.
- **(deferred)** §6.3 learned importance MUST NOT use signals the item itself can induce, such as the agent quoting it, and MUST NOT change laws.

### 6.3 Automatic usage in real prompts

Usefulness relies on `auto_usage` (tools and responses) and `used`/`ignored` reports in `agent_feedback`. Asking the owner for ratings is out of scope. There is no learned adjustment of `importance`.

Decisions, rules, and notes delivered in full in at least `demote_unused_min` distinct events (default 6) within the last `demote_unused_days` days (default 14), without automatic usage or a `used` report in that window, become pointers. Laws are never demoted for disuse, and a touched path keeps an item in full. A zero minimum disables the policy; full deliveries expiring from the window allow retries. The query is aggregated once per event; incompatible schemas do not demote items. Deliveries record `via` (`prompt` or `path`); path deliveries are excluded from the unused count and a touch of a trigger path is usage evidence only for prompt deliveries. Non-law items need `score ≥ full_min_score` (default 0.6) or a touched trigger path to go in full. In real mode a decision also needs a specific match in the current prompt (two distinct non-function keywords, or one single-word keyword with normalized idf ≥ 0.65 over every non-note item, decisions included, that reads like a name: capitalised mid-sentence at least as often as in lower case across item titles and bodies outside code, or containing a digit or hyphen; at most two promoted globals per event, chosen by score before packing, the rest keep their plain score; for a global item the single word must also not be common for the user (in at least 1.4% and at least 10 of their counted real prompts, once 500 are counted; a compound keyword is common when every part is; counted only while shadow telemetry is on), from the optional `prompt_words` table of folded words and counts, seeded once from the shadow log); notes are delivered only by a touched trigger path; the hook no longer prints a feedback request line (`[feedback] ask_every` is accepted but unused). Fixtures and events with nonempty `allowed_scopes` preserve the previous policy; `demote_bad_min` is legacy.

Candidates: active non-law items with origin `agent`. In real mode, without a touched trigger path, a candidate becomes a pointer when it has fewer than `candidate_sessions` confirmations (default 3; zero disables) and either the owner rated it `bad` or it has at least `candidate_sessions` unused trials. Counts start after the latest owner `bad`: owner ratings recorded after it, other evidence and trials from a later second. A contradicted candidate stays a pointer until confirmed. Confirmations are distinct sessions with automatic usage, an agent `used` report, or an opened pointer (never for an item the owner rated `bad`), plus owner `good` ratings. An opened pointer is a post-tool-use call that names the item explicitly, at most three ids per call, and whose `tool_response` shows the first 30 characters of each item's text (whitespace collapsed): `elo context ... --ids` as the program of a simple command in a Bash call (commands split on unquoted `;`, `&`, `|`, newlines, parentheses and backticks; `#` comments ignored), or `elo_context` with an `ids` array; `elo explain` and `elo_explain` do not count as explicit opens; the item must have been delivered as a pointer or summarized full item in the same session within the previous 20 events. It is stored once per session and item (a later open moves the time forward) in the optional `item_access` table, created on first use, so the schema version does not change. Real-mode pointer lines end with `→ elo context <scope> --ids <ids>`; benchmark output keeps the legacy line. Unused trials are distinct sessions within the last `demote_unused_days` days with a full prompt delivery and no usage evidence in that session; they age out, so a candidate is tried again. One aggregate query per event; incompatible schemas leave items without candidacy. Fixtures and benchmark events are unaffected.

Real prompt ranking: non-law items gain `[ranking] use_bonus` (default 0.05) when any `auto_usage`, `item_access`, owner `good` feedback, or agent `used` report exists in the last 30 days. Without any such evidence, delivery in at least five distinct sessions in that window (full or pointer, including path deliveries) subtracts `unused_penalty` (default 0.05). Decisions and notes created or updated in the last seven days gain `recent_bonus` (default 0.03). Windows include both endpoints and exclude future timestamps. Bonuses are additive, counted once per category, and never change laws. Configuration values must be finite and nonnegative; all zero preserves the previous ranking. The hook reads the usage evidence (one aggregate query) at most once every 600 seconds per session and keeps it in the session file; recency is computed on every prompt. Evidence recorded meanwhile counts from the next read.

A missing optional `item_access` counts as no access. Missing required tables or incompatible schemas disable all three adjustments until the next read (the failed read is cached like a successful one), without errors or schema changes. Fixtures and benchmark events retain their original scores. Adjustments affect ordering and the full/pointer score threshold after eligibility and relevance have been determined; existing candidacy, demotion, path, and specific-match policies still apply. Global promotion slots retain their original selection. Abstention and shadow gate telemetry use the original scores and ordering. `elo explain <id>` reports the current use, unused, recent, and total adjustments; these are a current-window calculation, not a historical event snapshot.

Set `[workspace] abstain_below = 0.6` to suppress non-law context when the best prompt-triggered non-law candidate (excluding touched-path items) scores below that threshold on real user prompts. It defaults to `0.0` (disabled); laws retain their usual delivery rules, touched-path items and the work board remain available, including touched-path pointers; other pointers and omission notices are suppressed when abstaining. Wordless/image-only fallback selection bypasses the gate. Pre-tool-use delivery and benchmarks are unchanged. Calibrate the threshold with `elo shadow calibrate`: shadow uses the same score and comparison, without a gap heuristic, and uses `workspace.abstain_below` when positive or `shadow.abstain_min_score` otherwise; shadow telemetry records actual `abstained` decisions and `elo stats` reports the abstained prompt percentage when enabled.

## 6.4 Calibrated confidence (after M1)

- Each candidate gets `p_useful ∈ [0, 1]`, a **calibrated probability** that the item is in `required` for the event. It comes from the raw score through a monotonic calibrator (isotonic regression; Platt scaling as fallback when labels are few) fitted on the benchmark `dev` split, never on `test`.
- **Calibration quality** is reported on `test`: Expected Calibration Error (ECE, 10 bins), Brier score and a reliability diagram. A calibrator ships only if its ECE is ≤ 0.05.
- `elo explain` shows `p_useful` per item. `min_p` (optional) MAY replace `min_score` as the relevance gate once calibration ships. Laws are never gated by `p_useful`.
- The calibrator is a small local file in `.elo/` with its training commit and metrics recorded. No network, and nothing learned leaves the machine.

## 6.5 Scoreboard (with M0)

- ELO keeps local, append-only counters per session: events, items emitted (full, pointer), bytes, laws delivered, abstentions, and cross-project emissions (items whose scope came only through explicit naming or a link, kept as an audit trail).
- **Usefulness signal:** automatic usage recorded by `record`/`record_response` in `auto_usage`, and agent reports in `agent_feedback`. `elo good`/`elo bad` remain legacy records and do not participate in the new unused-item demotion.
- `elo stats [--since date] [--by project|scope|kind]` prints the scoreboard. It shows automatic usage, agent reports, bytes per event, law delivery and `demoted (unused)`. `elo explain <id>` reports full deliveries, automatic uses, agent `used` reports and the window. `elo shadow calibrate` reports `agent ignored` as ignored reports divided by all agent reports tied to delivered items in the same event (`n/a` without reports).
- Scoreboard data is private to the workspace. Only aggregates that the user explicitly exports may leave it.

### Counted gain

`elo gain [--since <unix|Nd>] [--json]` is a read-only, compact summary, defaulting to the last seven days. The inclusive cutoff is Unix seconds, or a nonnegative number of 24-hour days before now. JSON uses `null` for “not measured” savings and unknown opens, and for averages/rates with no denominator. Empty windows say `no data` in text (`requests_seen = 0` in JSON).

- Requests seen are rows of `injected_events` since the cutoff; content means `used_bytes > 0`, abstention means zero bytes, not the selector's non-law abstention flag (which can coexist with laws). These are **recorded hook events**, including pre-tool deliveries: the table has no event-type column, so a pure user-request total cannot be reconstructed from it. Unrecorded requests are not counted.
- Injected bytes sum `used_bytes`, including the rendered envelope; the mean divides by events with content. Tokens are explicitly approximate: bytes / 4, not tokenizer output.
- Full items and offered pointers count `injections` rows since the cutoff (repeated deliveries count again). Opened pointers reuse `stats`' `pointer_opens`: distinct session/item pairs offered in the window with a recorded `item_access` at or after an offer. The denominator is distinct session/item pairs, separately reported from pointer emissions. Without the optional access table, opens are not measured, not assumed zero.
- Pointer savings sum UTF-8 body bytes per pointer emission in the window, only when that session/item has never been recorded as opened or delivered full anywhere in retained history. A body counts only if the item still exists and `updated_at <= injection.at`; the other emissions are counted apart (`pointer_unmeasured`) and never estimated. Without access tracking the component is not measured, except when no pointers were offered. This counts omitted body bytes, not net savings after pointer overhead; timestamps have second resolution and cannot distinguish edits in the same second.
- Summary savings read `.elo/shadow/log.jsonl` (the last record of a session/event wins) for nonempty events in the window. A full delivery counts when the rendered text carries its `… (full: elo context <scope> --ids <id>)` command and the item has not changed since the event: the saving is the body's UTF-8 bytes minus the excerpt and that command. Only deliveries recorded as full non-law injections of that event count. Without a readable log the component is not measured. A delivery whose item the same session opened at or after the event saved nothing (the body was read anyway) and is left out, whether or not the item changed since. Other deliveries whose item changed or was deleted are counted apart (`summarized_unmeasured`) (a whole body that itself ends with the open command and was changed later cannot be told apart and also lands there); events without a log record add nothing. Total savings is the sum of both components, present when both are measured. Logs and bodies are never emitted by `gain`.
- Detected use counts deliveries joined to `auto_usage` by session/event/item (the same identity used by `stats`); later evidence counts for deliveries in the selected window. Usage rate divides those deliveries by all full and pointer deliveries. Feedback is subjective and does not count as detected usage or savings.
- Laws count full law deliveries, split by `injections.via`: `path` versus `prompt`. Prompt origin also includes always-on laws and legacy rows backfilled as `prompt`; it cannot honestly be called proof of a keyword match.

No schema changes or new telemetry are required. Counts describe retained local evidence, not all historical activity, money saved, or measured model tokens.

## 7. Code map (M3)

- `elo map query --contains` performs literal substring matching after Unicode lowercase/NFC normalization and removal of `_` and `-`: `user_id` finds `userId`, `UserID` and `user-id`. Exact case-sensitive names come first, followed by literal case-sensitive substrings, then normalized matches, with file/line ordering within each group. Matching precedes the 1,000-result cap. Other punctuation remains literal; accents are preserved. This scans entity names without changing the map schema.
- Languages first: TypeScript/TSX/JavaScript (including Deno) and Rust. Rust calls are linked only when certain, within one cargo target (library plus main binary under `src/`; each `src/bin/x`, `tests/x`, `examples/x`, `benches/x`): see the [Guide](GUIDE.md#code-map) for the rules; method calls on values stay unresolved. `use` paths and `mod x;` link to the module file they name when every step exists and its parent declares it with a top-level `mod` (a `use` is not a declaration; `super` repeats; `crate::` starts at the root whose `mod` tree holds the file, unknown when both `lib.rs` and `main.rs` do). A file no root reaches through `mod` declarations gets no call edges. Only top-level items count as a file's own; inline `mod` blocks own their items, and a call inside one resolves only through `crate::`, `self` or `Self`. A `use` binds only at the top of a file (one inside a function or inline `mod` is not tracked; its names stay unbound). Inner functions and generic parameters shadow like locals. `#[path]` modules are not followed. A structural change to a Rust file (its top-level `mod` declarations, the kind, name or container of any entity it defines, or a Rust file appearing or vanishing) re-resolves every Rust file of its package, since it can change which files are compiled and which calls are certain; the hook skips that for a package over 300 Rust files (it re-resolves only the files whose edges pointed into the changed one) and marks the package, so the next `elo map sync` resolves it whole even with nothing changed on disk. Any other change (bodies, positions) re-resolves the file and the files whose edges point into it (entity ids move with positions). Types and methods count only in files reachable from a crate root, and a method only when its file shares a root with the caller. A renamed package (`[package] name`) re-resolves its Rust files on the next sync. Map schema v4 rebuilds older maps. `elo map sync` (not the hook) then runs rust-analyzer's SCIP index, when installed, once per outermost Cargo project, offline (macOS: `sandbox-exec` with the network denied), cached by a fingerprint of what rust-analyzer reads: the project's files (`.rs`, manifests and lock file by content, any other by size and modification time; hidden folders included, except those of tools and caches such as `.git`, `.idea`, `.vscode`, `.cache`, `.venv`; links followed), its `path` dependencies, Cargo configuration, toolchain files and build flags. The fingerprint cannot see every input of a build: other variables a build script reads and files in tool and cache folders are not tracked, so a result is reused for a day at most and `elo map sync --scip-fresh` (or `ELO_MAP_SCIP_FRESH=1`) runs it anyway. A failure is retried after an hour; past 200,000 files and folders rust-analyzer does not run; without rust-analyzer the links of an earlier run are dropped; it links only calls still unresolved with the same file, line and name, to the map's function or method whose body holds the definition, when the line leaves no doubt (as many calls of that name as the map recorded, each with a certain target, nothing else spelled the same, the target alone on its line, both files the version rust-analyzer read); a new run first re-resolves the project's Rust files with tree-sitter, so older links never survive. `ELO_MAP_SCIP=0` turns it off; `ELO_MAP_SCIP_TIMEOUT` (seconds, default 300). Others are best-effort.
- **Diff impact:** `elo map diff` reads `git diff -U0 <base>` plus untracked files in the repository of the current folder, parses the new and base versions of each changed file to find the entities whose lines changed, and lists their direct callers from the map (under the main checkout's path for a linked worktree); `--depth` adds transitive callers. The base must be a revision, never an option.
- **Diff memory:** the same report includes active, unexpired memory items matching a changed workspace-relative file through a path trigger (exact match or prefix with a trailing `*`, as in the hook), or a title/body code-path citation validated by §6.1.1 and matched by whole-component suffix. An exact backtick-delimited citation of a changed function, method or type also matches when its name has at least two alphabetic camelCase/snake_case parts or contains `::`; ordinary names and unquoted mentions do not match. Citations are Markdown inline code spans (CommonMark: a run of backticks closed by a run of the same length on the same line; title and body read separately; an escaped backtick is text); three or more backticks open a fence only at the start of a line; text inside fenced blocks of backticks or tildes is never read, and an unclosed fence hides the rest of the text. Items appear once, ordered law, rule, decision, note, pitfall, then by id, with id, kind, title and the first matching file or symbol as the reason. Text has a `memory` section with the total and at most 20 items; JSON has the complete `memory` array. Memory is opened read-only, with no creation or migration. If absent, incompatible or unreadable, the section/array is omitted and a single explanation is printed (`memory_unavailable` in JSON); the diff still succeeds. No scope restriction or map freshness guarantee is added; matches use the changed files and parsed entities already reported by the diff.
- Entities: file, function, method, class, component, **callback**. Anonymous functions get an identity from file + container + role, such as `Deno.serve#handler`.
- Edges, each typed and reported separately: `imports`, `calls`, `renders` (JSX `<X/>`), `registers_callback`, `re_exports`.
- Resolution goes through import bindings and `tsconfig` path aliases. Unresolved references are stored with location and reason (`dynamic`, `unknown-binding`, `computed-member`).
- Every reference query returns `{resolved: [...], unresolved: [...], coverage}`. ELO MUST NOT print a bare "0" when `unresolved` is non-empty for the queried file set.
- **Walk:** sync and the hook's one-file update skip build and cache folders, hidden folders (name starting with `.`) except `.storybook`, `.vitepress`, `.vuepress`, `.docusaurus` and `.github`, and linked git worktrees (a `.git` file pointing into `.git/worktrees/`); submodules are indexed. A folder named with `--target` is indexed even if it is one of them, is recorded in the map, and is then walked by every full sync and kept fresh by the hook.
- **Freshness:** the post-tool-use hook reindexes the one file an edit names, synchronously and without waiting for locks; every other change waits for the next `elo map sync`. A file changed after the last index is reported as `stale: [files]` in query results. Reindexing runs on `elo map sync` or a background watcher (deferred).

## 8. Database map (M4, deferred)

Postgres catalog plus migrations (libpg_query). Client calls `.from('t')…select/insert/update/upsert/delete` give `reads`/`writes`, and `.rpc('f')` gives `invokes`. Dynamic names are unresolved. Structural edges never claim access, and policies are reported, not evaluated.

## 9. CLI (initial)

```text
elo init                       create .elo/ and elo.toml (store schema version 1)
elo hook <event>               agent hook entry (JSON on stdin, see §5)
elo context <topic|project>    what would be injected, and why (explicit; may cross scopes)
elo add <kind> --scope ... --title ... [--supersedes id] [--expires date]
elo promote <id>               make a user-confirmed item a law
elo recall <query> [--history] [--scope ...]
elo explain [event]            candidates, scores, relevant set, what was dropped and why
elo doctor                     overlapping roots, oversized laws, generic triggers, store health
elo bench                      evaluation harness
elo stats [--since] [--by]     local scoreboard (§6.5)
elo gain [--since unix|Nd] [--json] counted savings, last 7 days (§6.5)
elo good|bad <id>              legacy owner ratings; not the current usage measure
```

## 10. Non-functional requirements

- **Reference machine for latency:** documented in `bench/README.md` (CPU, RAM, OS). The fixture is a 200k-line TS workspace with 2,000 items.
- **Latency protocol:** a fixed query and event set (`bench/latency.toml`). **Warm** means 20 discarded warm-up runs, then 500 measured runs in a fresh process each time, with the store in the OS page cache. **Cold** means the first run after writing a fresh copy of the store, reported as a separate number with no p95 claim. Report p50, p95 and max per operation.
- **Hook targets (warm, reference machine):** p95 < 100 ms with no synchronous reindex.
- **Map query targets:** p95 < 50 ms. `elo map sync` of one ≤ 2,000-line file < 200 ms.
- **No network** in the default build. CI runs the tests with networking disabled.
- **Distribution:** one self-contained binary per platform (macOS arm64/x64, Linux x64/arm64 musl, Windows x64). Optional LSP enrichment uses external language servers and is not part of the binary.
- **Store versioning:** schema version recorded from v1. Migrations run under an exclusive file lock, inside a transaction, with a backup before upgrading. A binary refuses to open a newer schema.
- **Paths:** stored normalized (forward slashes, resolved symlinks, case-folded on case-insensitive filesystems). Paths outside the workspace never activate a project.

### Resumed sessions and title savings

Session-start accepts an optional `source`. With `[hook] keep_state_on_resume = true` (default), `resume` (case-insensitive) preserves `served`, `law_full`, `law_titled`, `pointed`, `touched`, and `recent_prompts`. Startup, clear, compact, missing and unknown sources reset state as before. Setting the option to false also resets resumed sessions. The `compaction` event still clears delivery state and retains recent prompts. Work blocks and handoffs are unaffected.

Schema 8 adds `law_titles(session_id TEXT NOT NULL, event_seq INTEGER NOT NULL, item_id TEXT NOT NULL, full_bytes INTEGER NOT NULL, title_bytes INTEGER NOT NULL, at INTEGER NOT NULL)` and an index on `at`, through an additive migration from schema 7. Each pre-tool title records the byte lengths of the full and title lines using the same escaping and trailing newline as delivery; shared envelope overhead is excluded. Recording failure does not prevent hook output. `elo gain` reports `law_title_items` and `law_title_saved_bytes` in JSON and a separate law-title component in text. Savings are the signed sum of `full_bytes - title_bytes`, included in total saved bytes when the other components are measured. `--since` filters title records by `at`. A title longer than the full body contributes negative savings. Titles delivered before schema 8 were not recorded; a store still at schema 7 reports zero for them.

### LongMemEval retrieval benchmark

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
