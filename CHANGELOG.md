# Changelog

What changed in each version, in plain words. Each item says what was wrong before and what happens now. Full details are in [docs/SPEC.md](docs/SPEC.md).

## [0.3.18]

### What's new

- **Common words no longer bring whole laws.** Before, one everyday word in a prompt, such as "site" or "plan", brought every law with that keyword in full, even when the prompt was about something else. Now you can list those words. A law brought by one of them alone goes out as a title, once per session. Laws marked always, or tied to a file being touched, still go out in full. Laws matched by a second keyword are treated as before. The list is `generic_words` in the `[hook]` section, and it starts empty, so nothing changes until you fill it.

### Fixes

- **The replay reads current logs.** Before, `elo bench --replay` skipped prompts recorded by recent versions, because their time is stored in seconds. Now it reads both formats.
- **No false failure reminders after an edit.** Before, when a command edited files and ran a test, the text of the edited files could be read as the test's output, and a passing run brought the `on:fail` reminders. Now the text of the edited files is left out.

## [0.3.17]

### What's new

- **Fewer laws at once.** Before, a prompt could bring up to 28 laws in full, and the important ones got lost in the middle. Now at most 6 laws go out in full on keywords alone. The strongest match comes first. The others go out in one line with their titles and come back in full on a later prompt that names them. Laws marked always, or tied to a file being touched, are never held back. In the real log, deliveries with 7 or more laws went from 186 to 61, and none went past the byte budget. To change the limit, set `max_full_laws` in the `[hook]` section; zero turns it off.
- **The first laws are repeated at the end.** When 4 or more laws go out in full, the last line repeats the titles of the first two, because the end of a long text is read last.
- **Critical laws are marked.** Laws marked always, or with importance 0.95 or more, now say "critical".
- **Reminders when something fails.** Before, ELO only spoke when you typed or when the agent touched a file. Now an item with the keyword `on:fail` is delivered when a command or test fails, once per session.
- **Reminders from a date.** An item with the keyword `on:2026-12-20` is delivered from that day on.
- **Reminders for one moment.** An item with `on:once` and a file is delivered the first time the agent touches that file, and then it expires.
- **File triggers from the command line.** `elo add --paths` ties an item to files without importing JSONL.

### Before you upgrade

For Claude Code, run `elo setup` again to add the hook for failed commands.

## [0.3.16]

### What's new

- **Search understands time.** Before, `elo recall` ignored words like "last week" or "in March" and always favored the newest items. Now a question that names a time prefers the items recorded then, on your local calendar. It works in English and Portuguese: "yesterday", "two weeks ago", "last Saturday", "last month", "past two months", "in March 2024", "since July", "semana passada", "há 3 dias", "desde março". "Last week" is the previous week, Monday to Sunday.
- **Asking only about a time lists that time.** `elo recall "o que mudou ontem?"` now shows the items recorded yesterday. They are marked "(by date)". Before, it found nothing, or an old item that happened to contain the word "yesterday".
- **Plural and verb forms find each other.** Before, searching "doctors" did not find "doctor", and "visited" did not find "visit". Now English words are also searched in their other forms. Only whole words count, so "keys" finds "key" and "notes" finds "note", but not "notebook".
- **Items that answer more of the question come first.** Before, an item that repeated one word many times could rank above one that had several different words of the question. Now, for questions with two or more words, each item gets a share for how many of the question's words it holds, rare words counting more. One-word searches rank as before.
- **Measured on the public benchmark.** In the LongMemEval test, the right session now shows up in the top 5 results 98.1% of the time (before, 97.0%). All the right sessions show up 87.5% of the time (before, 85.5%). Questions that span several conversations went from 71.1% to 76.9%, and questions about dates from 78.0% to 81.1%. Each change was tuned on half of the questions and checked on the other half.

## [0.3.15]

### What's new

- **Search understands plain questions.** Before, `elo recall` only found items that had every word of the question, so "what did we decide about forget?" almost never found anything. Now it shows items with every word first, then fills the list with items that have some of the words. Those are marked "(some words)". Small words like "what", "should" or "won't" never bring a result on their own. In the public LongMemEval test, the right session now shows up in the top 5 results 97% of the time. Before, it was 10%.
- **Resuming a conversation no longer repeats deliveries.** Before, resuming a conversation reset the session, and ELO sent again every full law the conversation already had. Now it remembers what it already delivered. To turn this off, set `keep_state_on_resume = false` in the `[hook]` section.
- **Savings from law titles are counted.** Since 0.3.14, a repeated law goes out as its title only. `elo gain` now counts those saved bytes too. Counting starts when you install this version.
- **Forgetting a whole chain.** Before, `elo forget` refused an item whose older version was already archived. Now it accepts it. The new option `--chain` retires the item and every older version at once.
- **Public benchmark.** `elo bench --longmemeval` runs the public LongMemEval test on your machine, in temporary databases. Your own memory is never touched.
- **Release pages show what changed.** Each release page now shows this list, taken from this file.

### Before you upgrade

The database moves to schema 8 the first time this version runs. Older versions cannot open it after that, so keep a copy if you may want to go back.

## [0.3.14]

### What's new

- **Repeated laws go out as a title.** Before, every time the agent touched a file, the laws tied to it were sent again in full, even when the agent had just read them. Now, after a law is delivered in full once in the session, it comes back as a one-line title. After a compaction or a new session it goes out in full again. To keep full bodies, set `law_titles_on_repeat = false` in the `[hook]` section.
- **Fewer weak pointers.** Before, items with a low score could still show up as pointers. Now a pointer needs a score of at least 0.7. You can change it with `pointer_min_score` in the `[hook]` section.
- **Ranking learns from use.** Before, an item the agent really used ranked the same as one it always ignored. Now items used recently get a small bonus, and items delivered many times without use lose a little. Laws are never affected. `elo explain` shows the adjustment.
- **Maintenance finds conflicts and dead items.** `elo maintain` now lists laws that may contradict each other and old items delivered in five sessions without ever being used. It only reports them; it never changes anything.
- **Code changes show related memory.** `elo map diff` now lists the laws and notes tied to the files and functions you changed, laws first, with the reason for each one.

## [0.3.13]

### What's new

- **Long items are summarized.** Before, a long note or decision went out in full and filled the context. Now, in real use, bodies longer than 360 bytes go out as their first sentence plus the command to open the rest. Laws always go out in full. You can change the limit with `full_max_bytes` in the `[hook]` section; zero turns it off.
- **Warnings about code that is gone.** `elo maintain` now lists items that mention a code file that no longer exists, so outdated advice can be fixed.
- **Search understands code names.** Before, searching for "parse user id" did not find `parseUserId`. Now names written as `parseUserId`, `HTTPServer` or `user_id` are split into their words, both in the items and in the search.
- **Warning about similar items.** After `elo add`, ELO now shows up to three existing items that look like the new one, so duplicates are caught early.
- **See what ELO saved you.** `elo gain` shows how many deliveries, bytes and approximate tokens ELO saved, and how many delivered items were actually used. Use `--since` for a period and `--json` for scripts.

### Before you upgrade

The search index is rebuilt once (schema 7) the first time this version runs.

## [0.3.12]

### What's new

- **Better Rust call links with rust-analyzer.** Before, the code map could not tell which function a Rust method call like `value.m()` pointed to, so only about a third of calls were linked. Now, when rust-analyzer is installed, `elo map sync` asks it and links them: on this project, 2,661 of 2,686 known calls, none to a wrong target, in 10 to 20 seconds. It runs fully offline, with the network blocked, and with a time limit. The result is cached, so an unchanged project reuses it in 0.2 seconds. To install it: `rustup component add rust-analyzer`. To turn it off: set `ELO_MAP_SCIP=0`.

## [0.3.11]

### What's new

- **The code map reads Rust.** Before, the map only understood JavaScript and TypeScript. Now it also reads Rust functions, methods, types, calls and modules. A call is linked only when the target is certain; when in doubt it is left unlinked rather than linked wrongly. Editing a file updates the map in about 0.2 seconds.
- **See what a code change touches.** `elo map diff` lists the functions and types changed in your git diff and who calls them. Use `--base` to compare with another commit.
- **The map stays fresh for every language.** Before, the hook only refreshed the map after edits to JavaScript and TypeScript files. Now it refreshes it for every language the map reads.

## [0.3.10]

### Fixed

- **The code map no longer indexes copies of the project.** Before, `elo map sync` also indexed hidden folders and git worktrees, so a workspace with many worktrees grew to 155,704 files and 14 GB, and each query took 20 seconds. Now those are skipped: the same workspace has 6,626 files and 1.2 GB, and a query takes 0.9 seconds. Submodules are still indexed.

## [0.3.9]

### What's new

- **Opening a pointer counts as use.** Before, when the agent opened an item it was pointed to, ELO did not notice, so the item looked unused. Now, if the agent opens it in the same session soon after, it counts as use. That lets a held-back item prove it is useful. `elo stats` shows how many pointers were opened.
- **Maintenance finds items that replace others.** `elo maintain` now lists items whose text says they replace an older one while the older one is still active, and items that say they adjust another one. It only reports them; it never changes anything.

## [0.3.8]

### What's new

- **Items written by an agent are on trial.** Before, anything an agent saved was treated like an item from the owner. Now it starts as a candidate: it goes out in full while on trial, and if it is not used in three sessions, it becomes only a pointer until it proves useful. Items from the owner and laws are not affected. You can change this with `candidate_sessions` in the `[workspace]` section; zero turns it off.

## [0.3.7]

### Changed

- **Common words no longer trigger items on their own.** Before, a word you type all the time, like the name of your app, matched many global items in every prompt. Now ELO counts which words you use most (only the words and their counts, never your text). A very common word needs a second keyword before it brings a global item. On 720 real prompts, 9 noisy deliveries went away and 5 useful ones came in.

## [0.3.6]

### Changed

- **Global decisions and rules can be delivered in full again.** Before, they were capped just below the score needed for a full delivery, so outside a project they were only ever pointers. Now, when the prompt clearly names their subject, they go out in full, at most two per prompt. On 289 real prompts that got nothing before, 28 now get a useful item.
- **Notes are no longer sent with prompts.** Measured use of notes sent with prompts was 0%. They still go out when the agent touches one of their files, and `elo recall` still finds them.
- **At most three pointers per prompt.** Each item is pointed at most once per session.
- **No more feedback request line.** No agent answered it in four days, so it was removed.

## [0.3.5]

### What's new

- **ELO can stay silent when nothing fits.** Before, every prompt got something, even when the best match was weak. Now you can set a minimum score with `abstain_below` in the `[workspace]` section. Below it, only laws and items tied to the files being touched are sent. It is off by default. `elo stats` shows how often it stays silent.

### Changed

- **Calibration predicts exactly what the gate does.** `elo shadow calibrate` now uses the same score and threshold as the silence gate.

## [0.3.4]

### Changed

- **Fewer full deliveries of weak matches.** Before, notes, decisions and rules often went out in full on a single generic word. Now they need a score of at least 0.6, or the agent must be touching one of their files; otherwise they are a pointer. Laws are not affected. In real use this cut full deliveries of those items by about four fifths. You can change it with `full_min_score`.
- **Use is measured fairly.** Before, an item sent because the agent touched a file counted as used when the agent touched that same file, which proves nothing. Now that does not count.
- **Doctor warns about a database inside a subfolder.**

### Before you upgrade

The database moves to schema 6 automatically, with a backup.

## [0.3.3]

### Fixed

- **ELO finds the right database from any subfolder.** Commands and hooks now use the nearest folder above that has a complete `.elo/elo.db`, and skip incomplete `.elo` folders.
- **Hooks stay silent when the database is missing**, instead of failing.
- **Warning about nested databases.** `elo doctor` warns when a database inside a subfolder hides the workspace laws.

## [0.3.2]

### Changed

- **Unused items step back.** Before, a decision or note that the agent never used kept going out in full. Now, after six full deliveries in 14 days without use, it becomes a pointer. Laws are never affected, and an item tied to a file being touched still goes out in full.
- **Recent notes need a specific word.** Before, a recent note could come in on a single common word. Now it needs a specific word or two keywords.

## [0.3.1]

### Fixed

- **Folder patterns work in maintenance proposals.** Before, a path like `dir/*` was rejected even when the folder had files. Now it is accepted and matches files in any subfolder. Patterns that cannot work are refused with a clear message.

## [0.3.0]

### What's new

- **Agents can propose maintenance.** Two new tools let the agent list items and propose fixes, like narrowing a trigger or merging duplicates. Nothing is applied until you approve it with `elo maintain review --apply`. Laws need to be approved one by one.
- **Measure before turning on silence.** ELO now records, without changing anything, when it would have stayed silent. `elo shadow calibrate` shows which threshold would work best.
- **Agents can report what they used.** The agent can say which items it used or ignored. Reports are kept apart from your own ratings and do not change what is delivered.

### Changed

- **Much less noise per prompt.** Before, laws were repeated as reminders and pointers piled up. Now a law delivered in the session is not repeated until a compaction, and at most 8 pointers go out per prompt. In real use, pointers per prompt went from 13 to 1 (median), and the median delivery from 1,096 to 275 bytes.

### Before you upgrade

The database moves to schema 5 automatically, with a backup.

## [0.2.0]

### What's new

- **Self-update.** `elo update` downloads a new version, checks its SHA-256 checksum and replaces the binary, keeping the old one as a backup. `elo update --check` only looks.
- **Ready-made binaries** for macOS (Apple Silicon and Intel) and Linux (x86_64 and ARM), with checksums and build provenance.
- **Smarter selection.** Limits on pointers, use measured from the agent's answers, matching by conversation subject and better handling of rare words.

### Changed

- **Command options are in English** (`--scope`, `--apply`, `--format`…). The old Portuguese names still work.
- **Blocked tool calls explain why.** An enforced block now exits with code 2 and says the reason.

## [0.1.0]

### What's new

- First version: a local command-line tool, written in Rust, that stores your agent's memory in SQLite on your machine.
- Five kinds of memory (`law`, `rule`, `decision`, `note`, `pitfall`), with scopes, keywords and file triggers.
- Hooks that send the right memory with each prompt and before each tool call, within a byte budget.
- Tool guards that can warn about or block risky commands.
- A code map for JavaScript and TypeScript: who calls what, and what a change affects.
- Project board, handoffs between conversations, maintenance, statistics and a benchmark.
- Documentation in English and Brazilian Portuguese.
