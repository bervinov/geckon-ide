# geckon roadmap

Written 2026-12-04, after the git, debugger, problems and keys work. It covers
roughly the next six working sessions. It is a plan, not a promise: each stage
ends with a check, and what the check finds may reorder what follows.

Status, 2026-12-04, late: stages 1 to 4 are done, in code and under test; of
stages 5 and 6, what needs neither the screen nor an Apple account is done.
Everything is committed and on GitHub (`bervinov/geckon-ide`, MIT). What is
left is yours: the walk through the app (`docs/walkthrough.md`), a day of
use (stage 5; its on-screen benchmark was run on 2026-12-06), and signing
and updates (stage 6). Of stage 7, the agent's debugger is done; stage 8, the agent
saving its work and running the tests until they pass, is done. Stage 9,
twice as fast as Zed, was compared on screen on 2026-12-06 and is met,
with launch counted from what the system takes for any window (stage 17).
Stage 10, a test panel for the user, is done. Stage 18, the agent measuring
its own change before and after, is done. Stage 19, a trial of the agent
with a real model, is built and rehearsed; running it is yours
(`scripts/trial.sh`), since it spends on your key. Stage 20, the assistant
on OpenAI's and DeepSeek's models as well as Claude's, is done in code and
rehearsed against local stand-ins; the first real request to either is
yours too.

## Where geckon stands

About 62,700 lines of Rust on GPUI, 454 tests, and 25 more that are run by
hand: the ones that need a real language server or debugger, and the
measurements.

| Area | Has | Does not have |
|---|---|---|
| Editing | multi-cursor, folds, find/replace, search in files, soft wrap, sticky scroll, two panes, snippets (built in, the user's own in VS Code's format, and those of language servers) | vim mode |
| Languages | tree-sitter colours for 14 languages; LSP for Rust, Go, C/C++, Python, TypeScript: completion, hover, rename, format, quick fixes, references, problems list | language extensions |
| Git | changes, side-by-side diff, commit of files or single changes, discard or revert one change, branches, push/pull/fetch and fetch in the background, blame, history of the branch and of a file, a graph of every branch, merge conflicts, rebase with its conflicts, interactive rebase, stash | stopping at a commit to change it in a rebase |
| Debugging | DAP with LLDB: breakpoints with conditions and hit counts, stepping, variables, run to cursor, stdin | other adapters tested for real |
| AI | chat with tools (read, edit, create, list, search, run a command, problems, definition, references, MCP), problems an edit caused handed back, approval of commands, checkpoints that last, review of its changes change by change, the debugger (breakpoints, stops, values, steps), saving its own edits, the tests run and their failures read (Cargo, Go, pytest, Jest, node --test; other npm runners as text) with a cap per turn, measuring a command before and after a change and saying whether the difference is real, compaction, token counts, inline edit, Tab suggestions, project rules, prompt caching; what it runs sees its own edits, saved first; the models of Anthropic, OpenAI and DeepSeek, each with its own key; the trial's four jobs done by DeepSeek's real model | the trial with OpenAI's or Claude's model; other providers, and servers that only speak like OpenAI |
| App | settings file and screen, start screen, own keys, themes, session, terminal, benchmark harness, headless measurements, a trial of the assistant with a real model, recovery of unsaved text, crash log, optional auto-save | updates, signing |

## What the survey found

Four things matter more than any missing feature.

1. **Most of the work was not committed.** The repository had 6 commits, and
   on top of them about 14,000 changed lines and 28 files git had never seen,
   with no remote. Since late 2026-12-04 all of it is committed and pushed.
2. **Nobody has looked at it.** Every check so far reads state: what a panel
   would say, where the cursor is. No check looks at pixels, and screen access
   was declined, so layout, colour and clipping defects are unknown, not absent.
3. **Losing text was possible.** There was no recovery of unsaved buffers
   after a crash or a forced quit, no crash log, and files were re-read only
   when the window became active. Stage 1 dealt with this; see there.
4. **Speed had not been measured since the last 20,000 lines.** It was, on
   2026-12-06, on screen, against Zed and Cursor: see stage 9. Two things
   looked bad and were followed up the same day: key to screen 2-5 ms
   slower than on 12-04, which was the spread of the measure and not a
   change in geckon (stage 9), and 9 processor seconds of reading ahead on
   opening a large folder, which cost 5 J and are cheapest as they are
   (stage 16).

## The direction

Cursor is moving to agents that work away from the editor: subagents, plugins,
cloud and mobile. Zed is filling in the editor around its agent: a git graph,
agent threads, external agents, local models. (From their public changelogs as
of late 2026; I read summaries, not every entry.)

A one-person editor cannot match either list. It can be the place where the
agent and the tools of the editor are one thing. geckon already has, built in
and under test, what an agent needs to check its own work: the problems list,
the debugger, the terminal, the diff with single changes. None of that is wired
to the agent yet. That wiring is cheap now and is what neither a plugin nor a
cloud agent gets for free.

So the order is: make the ground safe, then make the agent use what is here,
then fill the gaps that hurt in daily use, then measure.

## Stages

### 0. Safe ground (mostly done 2026-12-04; the walk is yours)

- Done: committed in three commits (the vendored GPUI alone, then the rest of
  the code, then this roadmap; by area did not build commit by commit, the
  files lean on one another too much), author email moved to GitHub's
  noreply address, pushed to `github.com/bervinov/geckon-ide`, MIT licence.
- Left: a 30-minute walk through the app, `docs/walkthrough.md`, so the
  visual defects become a list.

Done when: there is a list of what looked wrong.

### 1. Never lose text (done 2026-12-04)

Why first: an editor is trusted with text before anything else.

What there is now:

- The text of every tab with unsaved changes is written to a record beside
  the session two seconds after it changes, and before its file is written
  over by a save. A record goes when its text is saved or given up. Records
  found at start were left by a run that did not end properly: their text
  comes back, each in its tab, still unsaved, and one undo gives the file as
  it is on disk. (`src/recovery.rs`)
- A panic is written to `crash.log` beside the session, with where it
  happened and how the program got there. "Open Crash Log" in the command
  palette shows it. (`src/crash.rs`)
- The open folder is watched through FSEvents (`src/watcher.rs`,
  `src/project/outside.rs`, since stage 9): an open file that something
  else wrote to is read again, files made, removed or renamed join or
  leave the list of files without the folder being listed again, and git
  is asked once per batch, also for a commit or a checkout made outside.
  This holds while the window is not in front too. What `.gitignore`
  excludes is dropped off the main thread, and ignored folders right in
  the open folder are left out by the system itself. Where no watcher
  runs (it failed to start, or `GECKON_NO_WATCHER` is set), the window
  looks every two seconds while it is in front, as before. A file with
  unsaved changes is never replaced: the status bar says so once, and
  saving asks "Overwrite", "Reload from Disk" or "Cancel".
- `"auto_save": true` in the settings saves a file two to four seconds after
  the last change, and at once when the window stops being the one in front,
  as it is, without tidying or formatting. The settings, keys and MCP files
  are left for a save by hand.

What the check found:

- A test starts a second process that keeps a record, kills it with SIGKILL
  and finds the text. Another ends a window without a question, opens the
  next and finds three tabs back, one of them of a file deleted meanwhile.
  That is the layer below the window and the layer of the window, each for
  real; the two together in the built app, killed while someone types, has
  not been done, because that needs the screen.
- The cost is what is typed in the last two seconds before a crash, and for
  a text over 1 MB, what is typed since the last pause of two seconds. A
  text over 32 MB is not kept aside at all.
- A record is given to the system, not forced to the disk, and a save still
  writes the file in place. The editor being killed loses nothing; a power
  cut in the seconds after a save still can. Closing that needs a forced
  flush on every save, which costs tens of milliseconds each time. Not done.
- With the watcher, a write shows in its tab 0.6 to 1 ms later (medians of
  three runs of 21, release build, headless; slowest 6 ms), the watcher
  is woken not once in 10 s of idling, and a build writing 10,000 files
  into an ignored `target/` costs the window nothing (the watcher's
  queue 7 ms in all, or nothing when `target/` was there from the start).
  The look it replaces took 1.2 to 1.6 ms every two seconds for 1,000
  folders. Under such a burst FSEvents may drop events and ask for
  everything to be looked at again: that costs one listing of the folder,
  at most one running and one waiting. Without the watcher, polling: not
  noticed until the window is left and come back to: a file written in
  place that is not open, and a file made in a folder that had none. At
  most 4,000 folders are looked at.
- Whether two seconds of polling can be felt in the idle numbers is for the
  benchmark of stage 5. By design it is a timer, one `stat` per open file on
  the main thread and one per folder off it, and no frame.

### 2. The agent sees what the editor sees (done 2026-12-04)

Why: this is the direction above, and the parts exist.

What there is now:

- Tools `problems`, `find_definition` and `find_references`, answered by the
  language server; a file that is not open is opened for the question and
  closed after it. (`src/tools.rs`, `src/language_servers.rs`)
- After a batch of edits, the problems the language server reports that were
  not there before the turn are added to the last edit's result, and the chat
  says how many new errors and warnings the edits left.
- A conversation past `ai_summarise_at_tokens` (150,000 by default) is
  summarised by the model with the same prompt and tools, so the request is
  read from the cache; the summary and anything after it go on.
- The tokens of the last request and of the whole chat are in the panel's
  header; checkpoints are written with the chat, with the text of the files
  they can restore, up to 8 MB.
- A turn that reaches 40 requests is told to stop and report instead of
  failing.

What the check found:

- The "done when" test runs against a fake language server and a scripted
  model over a local HTTP server: the edit breaks a caller, the model gets
  the new error in the edit's result, asks for the references and fixes the
  caller. Nothing was run against a real model or a real language server.
- A language server checks open files as they are typed; a caller in a file
  that is not open may only show its error after a save or a build.
- An edit batch can wait up to about two seconds for a server that follows
  the file and has nothing to say.
- The summary threshold is a setting because the context size of each model
  was not looked up. A single turn that outgrows the context still fails.
  Going back to a checkpoint from before a summary starts the conversation
  afresh.

### 3. Review what the agent changed (done 2026-12-04)

Why: it is what makes handing an agent a large task safe, and it is the
gesture people know Cursor by.

What there is now:

- Cmd-Shift-R, "Review Assistant's Changes", or the link under the turn's
  "Changed …" note goes through the files of the last turn that changed
  files, one by one, in the diff view, against the file as it was before the
  turn. Y keeps a change, U undoes it, Shift-Y and Shift-U do all of the
  file, `]` and `[` go to the next and previous file. Undoing is an edit in
  the tab, unsaved, that Cmd-Z takes back; a file the assistant made and
  nobody saved is closed when all of it is undone. The chat says how it
  went: "Review done: 2 changes kept, 2 changes undone."
- In the diff of your own changes, U reverts the change at hand to the last
  commit, in the tab, unsaved. (The gutter's "Revert Change" did this before
  for the change at the cursor.)

What the check found:

- The "done when" test: a scripted turn edits two files and creates a third;
  from the keyboard one change is kept, one undone, a file passed over and
  come back to, the created file undone, the rest kept. Nothing reaches the
  disk until saved.
- Only the last turn that changed files is reviewed. A review left half way
  is taken up where it was; one finished is not shown again.
- Starting a review marks that turn's edit cards kept: from then on the
  review is where they are undone.

### 4. Git for every day (done 2026-12-04)

Why: these are the reasons one still leaves for a terminal.

What there is now:

- "Git: Branch History" and "Git: File History" list the last 500 commits
  (of a file, through renames); a commit opens what it did to a file in the
  diff view, read-only.
- A file a merge left conflicts in has both sides tinted. With the cursor in
  one, the status bar offers "Take ours", "Take theirs", "Take both", also
  in the palette, with "Git: Next Conflict" and "Git: Abort Merge".
- A pull that stops at conflicts says so and what to do. While merging, the
  changes panel says how many files still have conflicts, its button is
  "Commit merge", it refuses while a file still has markers or is unsaved,
  and with no message of its own it uses git's ("Merge branch …").
- "Git: Stash Changes" and "Git: Unstash" (new files included; refused while
  a tab has unsaved changes, because a stash takes what is on disk).
- Every `git_fetch_minutes` (5 by default, 0 for never) the other side is
  asked what is new, quietly; the branch's ↑↓ counts show it. Not in a
  benchmark run.

What the check found:

- The "done when" test runs against a bare repository in a temporary folder:
  the background fetch shows ↓1, the pull stops at a conflict, a commit is
  refused, both sides are taken, the file saved, the merge committed with two
  parents, its diff seen in the history, a stash made and brought back.
- A rebase that stops (`pull.rebase = true` in the user's git settings) is
  not recognised as a merge: the conflicts are still tinted and resolvable,
  but continuing the rebase needs the terminal.
- A file's history, following renames, leaves merge commits out.
- No keys of their own for these yet: the palette and the status bar.

### 5. Measure and use it (half done 2026-12-04; the rest needs the screen and you)

Why: speed is half of what geckon is for, and use finds what tests do not.

Done: the measurements that need no screen, in `src/measure.rs` and two
ignored tests in `src/workspace.rs`. They print tables and check nothing:
`cargo test --release --offline -- --ignored measure_ frame_times --nocapture
--test-threads 1`. On this Mac, release build, 2026-12-04:

| What | Time |
|---|---|
| Open a 100 MB file (2.26 million lines), plain text or Rust | 34–37 ms |
| Memory for it | 100–214 MB (the higher figure counts the read buffer the allocator keeps) |
| Type a character in its middle; undo | under 50 µs |
| Find every "fn " in it (up to 10,000) | 14 ms |
| Save it | 66–76 ms |
| List a folder of 100,000 files in 1,000 folders | 120–130 ms |
| Go to file: match a query against them | 13–15 ms per keystroke |
| Find in files, a word in one file in 1,000 (all files read) | 1.9–2.5 s |
| Find in files, a common word (stops at 2,000 matches) | 13 ms |
| Git: what changed, in that folder | 200 ms (off the main thread, after every save) |
| Git: the last 500 commits | 7 ms |
| From the end of the pause in typing to a suggestion on show, with a model on this machine that answers at once | 0.5 ms, after the 350 ms pause |
| The whole window laid out and painted, without a screen | 0.44–0.48 ms |

What the check found:

- A 100 MB file is not where geckon is slow; a large repository is. Find in
  files reads one file at a time, about 40,000 files a second. Reading them
  on all 12 cores at once, in batches, was tried and measured: 4.0–4.3 s
  against 2.5 s, three runs each, nothing else running. It was taken out
  again; why parallel reads are slower here (the file system's locks, the
  slower cores holding up each batch) is not known, and a work-stealing
  version is the next thing to try.
- Git's status of that folder takes 200 ms. It runs off the main thread
  after every save, so it delays the marks in the file list, not typing.
- How long a real model takes to suggest is not measured: that is a paid
  request, and tests make none.

Left: the on-screen benchmark against the old numbers and Zed, and time to
the first frame, need an unlocked screen and nobody at the machine for four
minutes (`scripts/bench.sh`); and your day of using geckon on geckon, with a
list of stumbles in order of annoyance.

### 6. Out of the workshop (partly done 2026-12-04; the rest needs you)

Done:

- A settings screen (Cmd-,): every setting with what it does, changed with a
  click or from the keyboard, checked by the same rules as the file and
  written to it at once; what the file has that the screen does not show is
  kept. "Open Settings File" opens the JSON.
- A start screen in an empty window: what there is to do, each with its keys
  as they are bound now, the recent folders, and, on a first run, where the
  API key goes.
- A website, 2026-12-06: <https://ide.geckon.io>, from its own repository,
  `bervinov/geckon-site`. Its pictures of the editor are drawn in HTML from
  the theme, picker and panel code, and its text claims only what the code
  does; it says geckon is not released yet. Cloudflare Workers Builds
  deploys every push to that repository's main. When geckon gains or loses
  something the site names (a language, a test runner, a git action), the
  site needs the same change.

Left, and why: signing and notarisation need an Apple developer account, and
updates need a signed app and somewhere to publish it. Both are yours. Once
there is a signed build, the site is where its download goes.

### 7. The agent checks its work with the debugger (first part done 2026-12-04)

Why: "The direction" above says geckon's edge is an agent wired to the
editor's own tools. It had the problems list and the terminal; the debugger,
which exists and is under test, it could not touch. An agent that can stop a
program where it misbehaves and read the values, instead of adding prints and
guessing, is what neither a plugin nor a cloud agent gets.

Done:

- One tool, `debug`, with actions start, continue, step_over, step_into,
  step_out, evaluate, wait, pause and stop, and breakpoints (file, line,
  optional condition) with any of them. One tool rather than nine keeps the
  toolbox, which is sent with every request, small. The code is in
  `src/ai_panel/debugging.rs` and `src/debugger/agent.rs`.
- Every action returns once the program has come to rest, or after a minute:
  how it stopped, where, with the code around the line, the calls that led
  there, the local variables, and what it printed since the last report.
  A program still building or running after a minute is said to be so, and
  wait, pause or stop are offered.
- Starting needs the user's leave, as a shell command does; the card says
  what is built and run and where it will stop. Steps after that need none.
  What to debug is found as for F5; with several ways and none named, the
  model is given their names.
- It is the window's own debugger: the user sees the session in the debug
  panel, the line in the editor, and the breakpoints in the gutter, and can
  stop it. Stop takes away the breakpoints the assistant set, not the
  user's.
- Under test with the fake model and the fake adapter: a program that
  averages wrongly is stopped at the division, the variables and an
  evaluated divisor show the bug, it runs to the end, the session is
  stopped, and the code is fixed. The test is
  `the_assistant_finds_a_bug_with_the_debugger_and_fixes_it`.

What the check found, and what is left:

- Not yet tried with a real model, nor with the real LLDB adapter driven by
  the assistant (the debugger's own real-LLDB tests pass, and run by hand).
  Whether a model reaches for the tool unprompted, and how many steps it
  takes, is the next thing to watch in your day of use.
- The program is built from the files on disk, so the assistant's unsaved
  edits are not in it. The model is told; a way for it to save its own
  edits first would close the loop from a fix to a rerun, and is the
  obvious follow-up if use shows it is missed.

Then, in order, each for the reason given:

1. Find in files faster, work-stealing over the files: the one measured slow
   spot (1.9–2.5 s over 100,000 files); the batch version was slower.
2. Outside changes through FSEvents instead of polling: they show at once,
   not when the window is next in front.
3. Review of more than the last turn: a review left half way is lost when
   another turn changes files.

The first part was done when, in a test, the agent was given a program with
a bug, set a breakpoint, read a wrong value, and fixed the code: it was.

### 8. The agent finishes the job (done 2026-12-04)

Why: with stage 7 the agent had every tool to check its work, but not the
loop. Its edits stayed unsaved, so a build, the tests and the debugger saw
the old code, and it had to stop and ask the user to save. It could run the
tests as a shell command, but got back a page of output to read.

Done:

- `save_files`: writes the files it changed in the turn, or those it names,
  as the user's own save would (the record of unsaved text goes, a new file
  joins the file list). A file something else changed on disk is left for
  the user to decide. The diffs, the review and undo stay as they were.
  Saving made the folder of a new file if it was missing, for the user's
  Cmd-S too: a file the assistant created in a new folder could not be
  saved before, which the test of this found.
- `run_tests`: runs the tests the project's way (`cargo test
  --no-fail-fast`, `python3 -m pytest -q -rf`, `npm test`), optionally only
  those matching a filter, and gives back each failure with where it failed
  and what it said, or the compiler's errors if the code does not build.
  Cargo's and pytest's output is read; npm's is handed over as its last
  lines. It warns when files the turn changed are still unsaved. It asks
  before the first run; "Always allow" lets it run until geckon is closed.
- A cap of 10 runs per turn: past it the model is told to stop and say what
  still fails and what it tried. Each card says which run it is.
- The system prompt asks the model to finish: save, test, read, fix, again,
  without weakening tests, and to tell failures it found apart from those it
  caused. The code is in `src/test_runs.rs` and `src/ai_panel/finishing.rs`.
- Under test with real cargo on a small crate with two bugs (about a second
  to build): the fake model runs the tests, fixes both, forgets to save and
  is told, saves, and the tests pass. Also: the window's save of what the
  assistant made, a new folder included; reading Cargo's output in both of
  Rust's panic formats, compiler errors, and pytest's summary.

What is left, and why:

- A test panel for the user: done in stage 10.
- Not tried with a real model: how often it saves, tests and stops by
  itself is for the day of use to show.
- Jest, Go and others are not read, only shown. Go's `go test` is the next
  most likely; it is a parser of its own.

### 9. Twice as fast as Zed (goal set 2026-12-04)

Why: speed is what geckon is for, and the user set the bar: twice as fast
as Zed. That has to be a number on this machine to mean anything, so the
goal is set where the two can be measured side by side, and as fast as the
machine allows where they cannot.

`scripts/versus.sh` measures geckon, Zed and Cursor from outside, each with
a home folder of its own, on three things: nothing open, a folder of 100,000
small text files, and one text file of 50 MB (no code, so no language server
runs). Typing and scrolling cannot be compared that way: driving another
editor's window would need accessibility access, which geckon's tools do not
have.

Measured 2026-12-06 on this Mac (M4 Pro, 12 cores, 24 GB, macOS 27.0.1,
120 Hz), release build of dff868e, Zed 1.31.0, Cursor 3.33.23 not signed in.
Launch is the median of 5; the rest the median of 2 runs, idle taken from 45
to 55 seconds after launch:

| What | geckon | Zed | Cursor |
|---|---|---|---|
| Launch to first window, nothing open | 203 ms | 331 ms | 478 ms |
| Launch to first window, the folder | 219 ms | 350 ms | 501 ms |
| Quiet after (the folder) | 0.3 s | 1.8 s | 8.7 s |
| Processor seconds in the first 45 s, nothing open | 0.19 | 0.72 | 22.6 |
| Processor seconds in the first 45 s, the folder | 9.2 | 1.7 | 13.1 |
| Processor seconds in the first 45 s, the 50 MB file | 0.24 | 2.0 | 12.7 |
| Energy charged in the first 45 s, nothing open | 0.5-0.9 J | 1.3-1.5 J | 30 J |
| Energy charged in the first 45 s, the folder | 4.9-5.4 J | 3.5-3.8 J | 33.7 J |
| Idle with the folder: processor | 0.01% | 0.45% | 3.6% |
| Idle with the folder: wake-ups | 0.5/s | 17/s | 497/s |
| Memory, nothing open | 56 MB | 155 MB | 1,814 MB |
| Memory, the folder | 81 MB | 199 MB | 1,119 MB |
| Memory, the 50 MB file | 114 MB | 304 MB | 1,207 MB |
| Processes | 1, with git beside it for a moment | 1 | 15-18 |
| The application on disk | 30 MB | 181 MB | 1.4 GB |

What the numbers say, and what they do not:

- Against the goal of twice as fast as Zed: memory is met on all three
  (2.5-2.8 times less), idle processor and wake-ups are met many times over,
  and launch, as first stated, is not: 1.6 times faster, where 166 ms or
  less was asked for. Stage 17 found why it cannot be: an application that
  does nothing but show an empty window takes 198 ms by the same measure.
  The launch goal was restated on 2026-12-06 against that floor (see
  there), and as restated it is met.
- geckon loses one row, and by less than it looks. Given the folder, it
  reads the text of every file for its searches, for about 26 seconds at a
  pace that leaves the foreground alone (`WARM_PAUSE` in
  `src/search/cache.rs`): 9.2 processor seconds where Zed spends 1.7. But
  those are seconds of the slow cores at their lowest speed, and what the
  system charges for them is 4.9-5.4 J against Zed's 3.5-3.8 J for opening
  the same folder (three runs in front; Cursor 33.7 J). For that a first
  search of a rare word takes 38 ms rather than 1.9 s. Stage 16 looked for
  a cheaper way and found none.
- The numbers of 2026-12-04 for the folder were not a fair comparison, and
  are replaced here. The folder was under `target/`, which git ignores, and
  Zed does not list ignored folders until they are opened: its log showed
  1,001 entries of 101,001. The folder is now made outside the repository,
  and Zed's log shows all of them. Idle was then measured from 5 to 11
  seconds after launch, a stretch that today falls inside geckon's reading.
- Cursor's figures are a floor. It is not signed in, so nothing is indexed
  for the model, and it has no extensions but its own. The user's own
  Cursor, signed in, with one project and its extensions, measured as it ran
  (`WATCH=<pid> scripts/versus.sh`): 1,660 MB in 19 processes, of which
  about 450 MB are the extensions' own programs, 1.5% of a processor and
  131 wake-ups a second while idle.
- With nothing open, Cursor never goes quiet: 35% of a processor from 45 to
  55 seconds, in both runs. What its window shows then was not looked at
  (a fresh profile most likely shows its sign-in screen); one user reports
  the same of 3.19.13 on an M1 Pro, 50% in an empty workspace
  (forum.cursor.com, thread 171161).
- Idle energy is left out of the table: what the system charges a process
  (`ri_energy_nj`) came to 0-0.3 mW for geckon and Zed idle and 2 mW for
  Cursor, too small and too coarse to rank by. Wake-ups are the better
  sign of what an idle app costs a battery. Summed over the first 45
  seconds the same count is large enough to compare, and is in the table.
- Nothing published can stand in for the rows that could not be measured.
  Looked for on 2026-12-06: no measurement with a stated method exists of
  Zed's or Cursor's launch, idle cost or energy on macOS, nor of Cursor's
  typing delay. For Zed there are two by Typometer on an M2 Air (key to
  pixel 31.0 ms on average in 1.0.0, against 23.1 for VS Code and 20.7 for
  Sublime Text; zed-industries/zed issue 26900), by another method than
  geckon's own figure below, so the two are not to be set side by side.

geckon's own figures, from `scripts/bench.sh` and the headless
measurements, with the goals set for them. Key to screen was 27.5-31 ms on
2026-12-04 and 31.8-33.4 ms in the first run of 2026-12-06, which looked
like 2-5 ms lost. It was the measure's own spread: six more runs of the
same build that evening gave typing 18.4, 18.7, 19.7, 20.7, 28.9 and
29.4 ms, with the frame at 2.4-2.6 ms in every one. In the four fast runs
the display reported frames off its 120 Hz beat by 1-2 ms: it was setting
its own rate (ProMotion) and showed a frame sooner. An hour later five
rounds all came out at 30-32 ms. What the display does is not geckon's to
set, so `REPEAT=5 scripts/bench.sh` now gives medians and ranges, and two
builds are to be compared by those, run back to back, and by the time a
frame takes, which does not move with the display. The goal of 3 refreshes
(25 ms) is put at 4: at a steady 120 Hz, 30-33 ms is what this display
gives a frame that is drawn in 2.5 ms.

| What | Now | Goal | Why that goal |
|---|---|---|---|
| Key to screen (120 Hz) | typing 31.5 ms (30.3-31.9), typing slowly 33.2 (31.6-33.7), scrolling 31.4 (30.3-31.9): medians of five runs on 2026-12-06, a frame at 2.3-2.7 ms. With GPUI's steady frames the same runs gave 38.5, 38.4 and 39.7 ms. One run is no measure of it: see below | keep, at most 4 refreshes | the frame takes 2.5 ms; the rest is the display's pipeline, which geckon's changes to GPUI shortened by 7 ms |
| Find in files, a rare word, 100,000 files | 1.94 s | 100 ms when searched again | ripgrep itself takes 1.4-2.9 s on all cores and 1.55 s on one: opening the files is the cost, so only keeping their text beats it |
| Go to file, per keystroke, 100,000 files | 13-15 ms | 3 ms | a keystroke should not cost a frame |
| List the folder's files | 120-131 ms | 60 ms | |
| A 100 MB plain text file: memory | 214 MB | 120 MB | the same file as Rust takes 100 MB |
| Outside changes seen | within 2 s, polled | within 100 ms, told by the system | FSEvents instead of looking every 2 s |

Work on it is split four ways, each on a branch of its own, measured before
and after: find in files kept in memory; launch; FSEvents; and the large
folder and file (go to file, listing, memory). What each found is written
here when it is merged.

The large folder and file, done 2026-12-04 (headless, release build, three
runs each of the old and the new build back to back, while other builds
ran on the machine; medians):

| What | Before | After | Goal |
|---|---|---|---|
| Go to file, one query over 100,000 paths | 13.0-28.9 ms | 0.21-0.96 ms | 3 ms: met |
| Go to file, typing a query key by key, per key | (as above) | 0.04-0.5 ms, slowest key 1.3-3.9 ms | met |
| List the folder's files, the disk's cache warm | 121-202 ms | 45-52 ms | 60 ms: met |
| A 100 MB plain text file: memory | 214 MB | 115 MB | 120 MB: met |
| The same: opening it | 34-44 ms | 29-31 ms | not slower: met |
| Git: what changed in that folder | 190-204 ms | 150-169 ms | (no goal) |

- Go to file (`src/picker.rs`): paths that are ASCII, nearly all of them,
  are matched as bytes with no allocation, on all cores past 4,096 paths;
  only the 100 shown are sorted; and each key looks only at what the key
  before matched when the query only grew. Matching runs off the main
  thread, and Enter pressed before the answer comes matches there and
  then. A test holds the answers to those of the simple way on 30,000
  paths of every kind, key by key.
- Listing (`walk` in `src/project.rs`): `ignore`'s parallel walker on six
  threads (twelve were slower: the threads wait on each other in the file
  system), one list per thread, and one sort on all cores with a
  comparison that gives `Path`'s order without parsing the paths. A test
  holds the list to the old one with nested `.gitignore`, `.ignore`,
  negation and names that sort differently by bytes.
- Memory: the file was read whole into a string and then copied into the
  rope; macOS kept counting the freed string against geckon. It is now
  read into the rope a megabyte at a time. The 100 MB figure for Rust was
  the same cost hidden: measured second, it reused what the first file
  freed. The rope itself takes 114 MB for 100 MB of text.
- Git: the status (the 150 ms of it, looking at every file) now runs
  while the four small questions are asked. `core.untrackedCache=true`
  saved 4 ms of 158 and would write to the repository's index, so it was
  left out; `-c core.checkStat=minimal` and `--no-optional-locks` changed
  nothing measurable. Scanning for untracked files costs about 40 ms of
  it and cannot be dropped: they are marked in the file list.

Find in files from memory, FSEvents and launch, merged 2026-12-05:

- Find in files keeps each file's text once read (at most 256 MB, filled
  in the background after a listing). A rare word over 100,000 files,
  searched again: 2.10 s before, 67 ms with each file's stamp checked, 9 ms
  while the folder's watcher tells the cache what changed. The first
  search is no slower. The watcher tells the cache on its own thread, and
  a save tells it at once, so a search never gets text older than the disk.
- Outside changes are told by FSEvents within milliseconds instead of being
  looked for every 2 s.
- Launch: the first frame's fonts load on a thread of their own, the Metal
  pipelines are made off the main thread, and an untabbed window no longer
  asks AppKit for a tab group. 245 ms before, about 200 ms after, measured
  on a busy machine. Not yet the 169 ms goal. `GECKON_STARTUP_LOG=<file>`
  writes the time of each phase.

#### The night of 2026-12-05

Why: everything above was measured on a machine busy with four builds at
once, so the numbers are good enough to keep a change but not to claim the
goal. Two things are not met or are at risk: launch is about 200 ms against
169 ms, and the text cache adds 25-30 MB on a folder of 100,000 files,
which would take idle memory past half of Zed's 183 MB. And a cache that
answers searches without the disk has to be shown never to be wrong, not
only tested on a few cases. The night is for proving, then improving, then
measuring on a quiet machine.

Three branches at once, each measured headlessly (the screen may lock
overnight, and nothing is drawn on a locked screen), each with its builds
held to four jobs so that the machine does not run out of memory:

| Work | What done looks like | Why |
|---|---|---|
| Prove the text cache, go to file and the listing right | A test that, for minutes on end, writes, renames, removes and makes files (same-length writes, times set back, whole folders moved) while searching under the watcher, and holds every answer at each quiet moment to a search with nothing kept; the same for go to file and the listing against their simple versions. Any bug it finds, fixed. A short run in `cargo test`, a long one by hand. | A wrong search result costs more trust than any speed earns |
| Launch to the first frame | The time to the first frame sent, from `GECKON_STARTUP_LOG`, cut by what can be cut: the window shown before the session's folder is listed and its tabs read, nothing started before it that the first frame does not need, and the time before `main` (loading, binary size) looked into. Every change kept only if it measures faster. | The one goal not met |
| Memory with the text cache | Idle memory with the 100,000-file folder open and its text kept back under 91 MB, half of Zed, with idle processor and wake-ups unchanged: less bookkeeping per file (the cache keeps a second copy of every path), and whatever else the measurements point to. | So that one goal is not won by losing another |

Then, once those are merged, on the quiet machine: every headless
measurement five times with medians and spread, and the same on real code,
the 1.6 GB of Rust sources in the local cargo registry, copied, with
ripgrep beside it for find in files. `scripts/versus.sh` against Zed needs
the screen unlocked; it runs in the morning if the screen is locked at
night. The results go into the tables above.

What the night did (all merged 2026-12-05, 350 tests passing):

- Proof: randomized stress tests (`src/project/outside/stress.rs`, seeded,
  short runs in `cargo test`, long ones with `GECKON_STRESS_SECONDS`) ran
  about two hours against the kept text, the watched file list and go to
  file. They found 13 bugs, each fixed with a test of its own: text of a
  file written while ignored outliving the rule, a folder no longer ignored
  never watched, `.git/info/exclude` not taken as a rule, listings racing
  followed changes, changes between listing and watching missed, spellings
  in other capitals, hard links, a file replaced by an ignored folder, and
  a quadratic search for where matches sit on a 2 MB line (112 ms to
  0.14 ms). The two left open then were closed on 2026-12-05 (see "The
  tails of stage 9" below).
- Launch: 191 ms to 135 ms to the first frame with five tabs restored, 135
  to 130 ms with a folder and no tabs (time to the frame sent; the screen
  was locked). Tabs are parsed when first shown, a thread parses the front
  file and compiles the other languages' queries from the start of `main`,
  the window opens without AppKit's animation, the fonts are warmed. What
  is left is mostly AppKit's: about 80 ms before the app is launched.
- Memory: opening the 100,000-file folder and keeping its text went from
  36.5 to 15.3 MB; the text kept is now counted by place in the project's
  list, many texts to a piece. macOS keeps memory the allocator freed
  counted against the process, so the footprint follows the peak;
  `MallocSpaceEfficient=1` at launch gives it back (not used yet: unmeasured
  for typing, and the terminal's children would inherit it).

Measured on the quiet machine, 2026-12-05 03:00 (load 3, nothing else
building), release build, five rounds, median (lowest-highest):

| What | 100,000 small files | Real code: cargo's sources, 62,206 files, 1.5 GB |
|---|---|---|
| List the folder, cache warm | 42.7 ms (41.4-47.7) | 104.7 ms (103.4-107.2) |
| Go to file, per key | 0.47 ms (0.47-0.50) | 0.38-0.88 ms per query |
| Find a rare word, first search | 1.88 s (1.86-2.24) | 1.15 s; ripgrep `-l` 2.04 s |
| The same, searched again | 36.6 ms with stamps, 2.8 ms watched | 735 ms (cap reached: 22,622 files kept) |
| Text kept in memory | 16.6 MB counted | 256 MB, the cap; 285 MB as the system counts it |
| Idle for 5 s once kept | 64 µs of processor, 1 wake-up (run alone) | |
| Keeping everything in the background | 158 s | |

A 100 MB file: opened in 27 ms, typing and undo under 1 µs, 115 MB.

What the measurements say next, in order:

1. On a folder whose text is larger than the cap, the cache keeps whatever
   was read first, mostly large files, and repeated searches stay at 735 ms
   while it costs 285 MB. Opening a file costs about 20 µs whatever its
   size, so per byte kept the small files save the most: 81% of the files
   in cargo's sources are 16 KB or less and take 184 MB. Keep the smallest
   files first, and set the cap so that a large folder does not cost more
   memory than Zed uses for it.
2. Keeping 100,000 small files in the background takes 158 s, so for the
   first two and a half minutes searches read from disk. Its pace (lowest
   priority, a rest every 32 files) was chosen without measuring what it
   costs the foreground; measure that, then go as fast as costs nothing.
3. On screen, in the morning: `scripts/versus.sh` against Zed for launch
   and idle memory, with the screen unlocked. Still to do: it needs you.

Items 1 and 2, done 2026-12-05 (merged; 353 tests; the long stress run
300 s on two seeds, every answer right):

- The smallest files are kept first: files are grouped into classes of
  doubling size, and a file can push out only files of a larger class, in
  the background fill and when a search keeps what it read. The fill asks
  for a folder's sizes in one call and reads smallest first.
- The cap is now 64 MB, chosen by measurement on cargo's sources (three
  processes per cap):

  | Cap | Before: files kept, searched again | Now: files kept, searched again (watched) | Now: memory |
  |---|---|---|---|
  | 64 MB | 5,244, 1.03-1.12 s | 38,793, 555-561 ms (517-527) | 86-87 MB |
  | 128 MB | 13,880, 879-953 ms | 47,291, 445-480 ms | 156-158 MB |
  | 256 MB | 22,622, 730-788 ms | 55,341, 352-366 ms | 297-301 MB |

  Each doubling of the cap saves about 100 ms and costs about 70 MB. With
  64 MB geckon stays under Zed's 183 MB on the largest folder; past about
  80 KB a file costs more to read than to open, so no cap short of the
  whole 1.5 GB makes that folder fast again. A folder of 100,000 small
  files needs 17 MB and is kept whole.
- The fill runs at utility priority instead of background: there a 1 ms
  rest lasted 48 ms. Keeping 100,000 small files takes 26 s instead of
  157 s, and a search of other files from disk meanwhile takes 60.0 ms
  against 60.6 ms with nothing filling; resting less often cost such a
  search up to 78 ms, so it was not taken.
- Left: with the cache full, each new file list still asks for the sizes
  of every file not kept before finding that nothing fits (140-160 ms of
  low-priority work on cargo's sources); reading from a cold disk after a
  reboot is not measured.

#### The tails of stage 9, 2026-12-05 (356 tests)

- A full cache no longer asks again for the sizes of the files it could
  not keep: they stay in their slots, follow the folder to its next list
  and go when the file changes. On cargo's sources at the 64 MB cap,
  filling again after a new list takes 6.4 ms (6.3-8.9) instead of 68 ms
  (67-75), measured in the test thread's priority; memory and search times
  unchanged.
- The rules outside the folder are watched: the `.gitignore` and `.ignore`
  files of the folders above it, the global excludes file and the git
  settings that name it, one file each, there or not, and through symbolic
  links. FSEvents tells of each alone, nothing else of the folders they are
  in. A change lists the folder again; a change to the settings starts a
  new watcher, since they may name another file.
- A hard link made from outside the folder is told of only as a change to
  the folder the file is in, and the file's removal after it not at all
  (tried: link made and removed, file removed, nothing told). On such a
  change, the folder's files with another name, or changed in the last
  10 s, are followed like other files of more than one name, so their
  removal is found with the next change of anything else. A removal with
  nothing else changing after it is still found only when the folder is
  listed again.
- Not done, by measurement: parsing the restored tabs ahead in idle time.
  The 20 largest files of geckon's source (35,765 lines) parse in 116 ms
  and their trees take 59 MB, about 1.7 KB a line. Parsing every restored
  tab ahead would save 5-10 ms once per tab, the first time it is shown,
  and cost tens of megabytes of idle memory, which is one of the measures
  against Zed. Tabs stay parsed when first shown.
- CI checks out with `actions/checkout@v5` (Node.js 24).

### 10. Tests for the user (done 2026-12-05)

Why: stage 8 taught the assistant to run the tests and read what failed,
but the user still runs them in the terminal and reads a page of output.
The reading is done and under test; what is missing is the user's way in.
It is also what the day of use will lean on most after the editor itself.

What done looks like:

| Part | Done when | Why |
|---|---|---|
| A Tests panel in the side bar | It shows the last run: how it went and how long it took, then each failure with where it failed and what it said; a click or Enter goes to the line; Escape goes back to the file | The failures are a list to work through, as the problems are |
| Run Tests (Cmd-Shift-T), Stop | Everything is saved first, as for debugging, so that what is tested is what is on screen; the run is off the main thread and can be stopped; the panel counts the seconds while it runs | Tests take long enough to want to keep typing, or to give up on |
| Compiler errors as places | When the code does not build, each error is a row with its place, like a failure | It is the most common reason a run says nothing about the tests |
| pytest's lines | A pytest failure has its line, read from the traceback, not only its file | Without the line a click only opens the file |
| The assistant's runs shown too | A run the assistant makes shows in the panel as the user's would | One place for what fails, whoever ran the tests |

Left for after: Go's `go test` and Jest read as Cargo and pytest are.

Done (362 tests passing):

- `src/tests_panel.rs`: the Tests panel in the side bar, its switch in the
  status bar ("Tests", "Tests …", "Tests ✓", "Tests ✕ 2"), Run Tests
  (Cmd-Shift-T), Stop Tests and Show Tests in the Debug and View menus and
  the palette. A run saves every tab first, as debugging does, keeps the
  keyboard in the file, counts the seconds, and stops with all it started
  when asked or after 30 minutes. A failure's message shows under it and
  folds away with the left arrow; Enter or a click on any of its lines
  goes to the place.
- Compiler errors are failures of their own, with their place and the
  code the compiler showed; the assistant is told what it was told before.
- pytest failures have their line, taken from the traceback's last line in
  the test's own file, for tests in classes as well.
- The assistant's runs show in the panel, marked as its own; a run of the
  user's going on is not pushed aside by them.
- Under test: the reading of both kinds of output, a stopped run, and the
  window with real cargo on a small crate: an unsaved line is saved and
  seen by the tests, typing goes on during the run, and a click on the
  failure lands on its line.
- Not looked at on screen: the walkthrough (`docs/walkthrough.md`, step 14)
  now covers the panel.

Next, done 2026-12-05: the one test at the cursor. Why: a whole run of
geckon's own tests builds and runs 360 tests; while mending one, the
user wants that one, in a second, without typing its path.

| Part | Done when |
|---|---|
| The test at the cursor | Found from the syntax tree: in Rust the function marked `#[test]` (or `#[tokio::test]`, `#[gpui::test]`, any attribute whose last word is `test`) around the cursor, or on the attribute above it, with its path from the crate's root through the file's modules and the inline ones; in pytest the `test` function and the `Test` classes around it. Outside a test but in a module of tests (Rust) or a `Test` class (pytest), that module or class |
| Its command | Cargo: the exact path, `-- --exact`, and `-p` with the package when the file is in a member crate other than the folder's own; pytest: the node id. npm: said plainly that one test cannot be picked |
| Run Test at Cursor (Cmd-Alt-T), and Run Again | Saved first like the rest; the panel's Run Again repeats the last run of the user's, one test or all |

What was done (366 tests passing): `Syntax::scopes_at` gives the
functions, classes and modules around a place with their attributes or
decorators, comments between them skipped; `test_runs::picked` makes the
test's path and command from them, and says why not when the cursor is in
a function that is not a test or outside any. Under test: the scopes in
Rust and Python, the paths of every kind of file in a package (`lib.rs`,
`mod.rs`, a binary's own files, `tests/`) and a member crate with `-p`,
pytest's node ids; and in the window with real cargo, one test of two
run alone from inside it and from its attribute, Run Again, the module,
and the message outside any test.

Then, done 2026-12-05: Go and JavaScript. Why: those were the two left
for after, and after Rust and Python they are what most projects test in.

| Part | Done when |
|---|---|
| Go | `go test -json ./...`, read event by event: each failure with the `file_test.go:12` it logged, or the line of its own test file a panic's trace goes through; a test with subtests counted by them; a package that does not build told by the compiler's errors with their places, while the other packages' tests still count |
| Jest | Known from a test script that runs `jest`, run through `npm test` with `--json --testLocationInResults` and read from that report: the groups and name of each failure, its message without colours or stack, the line of the test file its stack goes through; a test file that cannot be run is a failure that says why |
| node --test | Known from a test script that runs `node --test`, its report asked for in TAP through `NODE_OPTIONS`, because Node takes no options after the files a script names; failures with their groups, message and line; a file that does not parse says what Node said of it |
| The test at the cursor | Go: the `func TestX` around the cursor in a `_test.go` file, run alone in its package; Jest and Node: the `describe`, `test` and `it` calls around it with a name in quotes, run by their whole name (Jest also by the file), a group with all of its tests |
| The whole of what is read | Test runs keep the whole of their output, up to 64 MB, rather than its first 8 KB and last 24 KB, which other commands still keep: a report in JSON is one line, and Go's failures can be anywhere in it |

What was done (374 tests passing): `src/test_runs/go.rs` and
`src/test_runs/js.rs`; `Syntax::scopes_at` also finds Go's and
JavaScript's functions and JavaScript's test calls; `command::run_whole`.
Under test: real `go test` on a module of two packages (a failure, a
subtest, a panic, a skip, a package that does not build, nothing that
builds, one test alone) and real `node --test` through npm with a script
that names its files (failures in and out of a group, quotes in a name, one
test, a group, a file that does not parse). Jest is not on this Mac, so it
is read under test from a report written as Jest writes it, not from a
real run: that waits for your yes to download it.

Left for after: Vitest and Mocha, whose output is still handed over as it
is; Go's subtests and table tests at the cursor, which run with their test.

### 11. Themes (done 2026-12-05)

Why: geckon had two themes, both in the colours of One Dark, so it looked
like many editors. You asked for about thirty. Each of about a hundred
colours written by hand for thirty themes would be three thousand numbers
to keep right; so a theme is a few colours chosen by eye, and the rest is
worked out from them, with the contrast the tests already ask for made
sure of, not hoped for.

| Part | Done when |
|---|---|
| A theme is data | A ground, a text colour, an accent, nine colours of code and red, green and yellow; the panels, bars, tints, line numbers and the terminal's sixteen colours are worked out from them; a colour that would be hard to read is moved towards the text until it is not. The two themes there are stay exactly as they are |
| About thirty themes | Of our own, dark and light, each with a name; none copies another editor's theme |
| Choosing one | Switch Theme opens a list of them all with "auto" first; moving through it shows each at once, Escape puts back the one there was, Enter keeps it in the settings. The settings file and screen take any theme by name |
| Under test | Every theme passes the contrast checks the two had to: text, glanced-at text, line numbers, tints, the terminal's colours, and the parts of the window told apart |

What was done (367 tests passing):

- `src/theme/specs.rs`: 32 themes, 19 dark and 13 light: the two there
  were (unchanged, colour for colour), Graphite, Gecko, Midnight, Ember,
  Deep Sea, Plum, Moss, Carbon, Dusk, Copper, Aurora, Sakura, Arctic, Ink,
  Coffee, Forest, Violet Night, High Contrast Dark; Paper, Sand, Snow,
  Mint, Rose, Lavender, Sky, Cream, Stone, Sage, Dawn, High Contrast
  Light. Each is 14 colours; the 100 roles are worked out once, at the
  first colour asked for.
- What is worked out is made readable, not hoped to be: a colour short of
  the contrast its role needs is moved towards the text's end until it
  has it, and a tint is made fainter until the text under it reads. On a
  ground too dark to darken, panels and bars are lightened instead. A
  light theme's highlights use a clearer yellow than its text does, which
  would come out brown.
- Switch Theme lists them all, "auto" first, on the one in force; the
  arrows and typing show each at once, Escape puts back the one there was,
  Enter keeps it. The settings file and screen take every name.
- Under test: the contrast checks over all 32, each name and title once,
  no two alike in ground and accent, dark grounds dark and light ones
  light, the list with its preview, Escape and Enter, and the settings.
- Looked at, but not in geckon: a page that draws a small geckon window in
  each theme from the worked-out colours, looked over in a browser; one
  fault found there (brown highlights in light themes) and mended. How they
  look in the app itself is for you to see (`docs/walkthrough.md`, step 3).
  `cargo test -- --ignored print_the_themes --nocapture` prints them all.
- The app icon, redrawn (2026-12-05): first as a flat paw drawn in SVG,
  chosen from four ideas; then, the same day, your own logo took its
  place: a lime gecko's paw whose five round toes flow out of the palm.
  `assets/logo.png` is that logo on a transparent ground, trimmed to the
  paw, with the faint haze that lay around it in the picture taken away
  and the paw given one flat colour (#CBF70C), so it shows no dark rim on
  a dark ground. `scripts/logo.swift` puts it on the dark violet square
  in the middle of a 1024-pixel canvas, as `assets/icon.png`, which
  `scripts/bundle.sh` keeps as it is. It still reads as a paw at 16
  pixels.

### 12. The branch graph and rebase (done 2026-12-06)

Why: the Git row of "Where geckon stands" lacks exactly these two. Today
the history is a list of one branch's commits in a picker, so how
branches part and meet cannot be seen; and bringing a branch up to date
with `main` means a merge commit or the terminal. Both are daily work.

| Part | Done when | Why |
|---|---|---|
| The graph | "Git: Branch Graph" lays the commits of every branch out over the editor, the latest first: a line for each branch, a dot for each commit, merges and forks joined; the branches, tags and HEAD named at their commits; the subject, author and when | To see where a branch stands against the others before acting on it |
| Moving in it | Up and down, Page keys, Home/End; Enter on a commit lists its files and shows what it did to one, as the history does; Escape closes | The commit list's ways, kept |
| Rebase | From the graph, R on a commit or a branch's label rebases the branch the folder is on onto it; "Git: Rebase onto Branch…" asks for the branch. Changes not committed are put aside and brought back (`--autostash`) | Up to date without a merge commit |
| Conflicts in a rebase | A rebase stopped at a conflict says so in the changes panel, with the files; they are resolved as a merge's are; "Continue rebase" goes on once no conflict is left, and "Give up rebase" puts everything back | A rebase that stops is the case that needs help, not the one that does not |
| Under test | The layout of lanes on forks, merges, octopus merges and branches that end; and rebase, its conflicts, continuing and giving up, on local repositories in temporary folders, no network | |

Left out: an interactive rebase (reordering, squashing, editing
messages): it is a different screen, and the terminal does it today.

What was done (384 tests passing):

- `src/graph.rs` lays the lanes out: a commit takes the lane that waits
  for it, or the first free one; its first parent goes on in that lane,
  each other parent joins the lane already waiting for it or a new one;
  lanes freed at the right are given back. Under test: a line, a branch
  and its merge, branches never merged, an octopus merge, a history cut
  short.
- `git::graph` reads every branch here and elsewhere and the tags (not
  the stash), in date order with each commit before its parents, with
  their names; `src/graph_view.rs` draws them over the tabs: lines and
  curves in eight colours, a dot with a hole at the folder's commit,
  the names as tags, then subject, author, when and id. Up/Down,
  Page Up/Down, Home/End, Enter or a double click for the files of a
  commit (their diff opens over the graph and Escape goes back to it),
  R to rebase, Escape to close. Ctrl-Alt-G, Git ▸ Branch Graph and the
  palette open it.
- `git::rebase` (with `--autostash`), `continue_rebase` and
  `abort_rebase`. A rebase that stops says so; the snapshot knows the
  branch being rebased; the changes panel names it, says "rebasing, N
  files with conflicts" and its button becomes "Continue rebase", which
  refuses while a conflict is left or a resolved file is not saved. A
  commit whose change was already there is left out rather than stopping
  the rebase again. The status bar's links read "Take the base" and
  "Take yours" in a rebase, where git's "ours" is the other side. "Git:
  Rebase onto Branch" asks for the branch; Continue and Give Up Rebase
  are in the Git menu and the palette, giving up asks first.
- Under test, on repositories in temporary folders: the graph's commits,
  parents and names; a rebase with a change not committed; a rebase that
  stops, is given up, is resolved and continued; one whose commit comes
  to nothing; and in the window, the graph's lanes before, during and
  after a rebase started with R, the refusal to rebase a branch onto
  itself, Enter on a commit, the conflict resolved in the editor and the
  rebase continued.
- Not looked at on screen: how the lanes and curves look is for you to see
  (`docs/walkthrough.md`, step 22).

### 13. Snippets (done 2026-12-06)

Why: the Editing row of "Where geckon stands" lacks them, and every editor
someone would come from has them. Today a language server's snippet is
flattened to plain text, so `for ${1:item} in ${2:items}` lands without
anywhere to type: the names have to be found and selected by hand. Small
shapes typed many times a day (a test, an `if err != nil`, a `describe`)
are the case snippets are for.

| Part | Done when | Why |
|---|---|---|
| The syntax | Bodies are written as VS Code writes them: `$1`, `${1:default}` with others inside it, `${1\|one,two\|}` (the first choice), `$0` for where the cursor ends, `\$` and `\}`, and the variables `TM_SELECTED_TEXT`, `TM_FILENAME`, `TM_FILENAME_BASE` | So the snippets people already have, and those language servers send, work unchanged |
| Expanding | Tab after a snippet's prefix puts its body in place of the prefix, the lines after the first indented as the line is; an open completion menu and an AI suggestion still take Tab first | Tab is where every other editor expands them |
| Moving between places | The first place to type is selected; Tab goes to the next, Shift-Tab back, the last Tab to `$0`; a place written twice is typed in at once with a cursor at each; Escape, or moving the cursor away from the place, ends it | The point of a snippet: type the names, not find them |
| Built in | A few for Rust, Python, Go, JavaScript and TypeScript: a function, a test, a loop, the error check | Useful on the first day, before anyone writes their own |
| The user's own | `snippets.json` beside the settings, in the format of VS Code's `.code-snippets` files (a name for each, with `prefix`, `body`, `description`, `scope`); "Open Snippets" opens it, saving it puts it in force and says what in it is wrong; one of the user's with the prefix of a built-in one replaces it | A file one can copy snippets into from VS Code; the same way as the keys file |
| From language servers | Completions sent as snippets keep their places to type in: geckon tells servers it takes snippets, and accepting one expands it as above | rust-analyzer's `fn`, `match` arms and call arguments come as snippets |
| Under test | The parsing, the indent, the places with their mirrors, Tab, Shift-Tab and Escape, the cursor leaving, undo, the user's file and its errors, a server's snippet | |

Left out: transforms of variables (`${1/(.*)/${1:/upcase}/}`) and the rarer
variables (dates, clipboard, line numbers): little used, and the text stays
readable without them; a picker of snippets: the completion menu is where
they would go, and that is a later step.

What was done (399 tests passing):

- `src/snippets.rs` reads a body into its parts and writes it out for the
  line it goes on: places with what they hold, places inside places,
  choices, mirrors that share the first default written, the three
  variables with their defaults, escapes; anything that is not a place
  after all stays as text. Lines after the first take the line's indent
  and tabs become spaces. The built-in sets: 10 for Rust, 7 for Python, 6
  for Go, 8 for JavaScript, TypeScript and TSX.
- `src/editor/stops.rs` holds the snippet in hand. Tab after a prefix
  (the longest that fits, not the end of a longer word; the user's before
  a built-in one of the same length) expands it as one step to undo and
  selects the first place, every range of it with a cursor. The places
  move with every edit and grow with what is typed in the one in hand;
  Tab and Shift-Tab go between them, the last Tab to `$0`. Escape, undo,
  new text, or a cursor outside the place ends it, and Tab is Tab again.
  An open completion menu and an AI suggestion still take Tab first.
- `snippets.json` beside the settings, in VS Code's `.code-snippets`
  format; `scope` takes geckon's names and VS Code's (`typescriptreact`,
  `cpp`, `shellscript`). "Open Snippets" (palette, and geckon ▸
  Snippets…) writes it out with an example the first time; it is read at
  start and on every save, and what is wrong with it is named in the
  status bar.
- Language servers are told geckon takes snippets; a completion sent as
  one shows its plain text in the menu and, accepted, gives its places.
  `lsp::snippet_text`, which flattened them, is gone.
- Under test: the parsing, mirrors, places inside places, escapes, the
  indent, variables, the choice of prefix, every built-in body; in the
  editor, Tab through a Rust `for`, a Go `for` typed in at three places at
  once, Escape and leaving the place, a plain Tab where there is no
  snippet, the user's snippet over a built-in one, a server's snippet
  accepted from the menu, and undo; in the window, the file opened,
  saved with a slip in it, and its snippet used. The real rust-analyzer
  test passes with snippets on.
- Not looked at on screen: the selection at each place (`docs/walkthrough.md`,
  step 15).

### 14. Interactive rebase (done 2026-12-06)

Why: it is the one thing the Git row of "Where geckon stands" still lacks,
and stage 12 left it out. Before a branch is pushed or merged its commits
are tidied: "fix typo" folded into the commit it fixes, two commits put
the other way round, a message said better, an experiment dropped. Today
that means the terminal and git's todo file in a text editor, which is
where people get lost (one wrong word and the rebase does something else).

| Part | Done when | Why |
|---|---|---|
| Starting it | In the branch graph, I on a commit lists the commits of the branch the folder is on that come after it, oldest first, as git does | The graph is where one sees which commits to tidy and where they start |
| The plan | Each commit has what is to be done with it: pick, reword, squash (into the one above, both messages kept), fixup (into the one above, its message dropped), drop; P, R, S, F, D set it; Alt-Up and Alt-Down move a commit; what each will become is plain to see | git's todo file, without its syntax |
| Rewording | R opens the commit's message below the list to be rewritten there; Enter keeps it | A message is written once, before the rebase, not in an editor git opens half-way |
| Running it | Enter runs the plan; changes not committed are put aside and brought back. A plan that cannot work (a squash with nothing above it) says so and does not start. Commits after a merge are refused: the plan is for a straight line | |
| Conflicts | A conflict stops it as a plain rebase stops: resolved in the editor, Continue rebase or Give up rebase, and a message rewritten before it still applies after | Reordering is what makes conflicts |
| Under test | Reordering, dropping, squashing, fixing up, rewording, a plan refused, a conflict continued, on local repositories in temporary folders; the plan's keys; and in the window, a plan made from the graph and run | |

Left out: "edit" (stopping at a commit to change its files) and "exec":
they need the rebase to wait while the user works, which the conflict
path does only for conflicts; splitting a commit; `--rebase-merges`.

What was done (403 tests passing):

- `git::rebase_plan` lists the commits after the one chosen, oldest first,
  with their whole messages; it refuses a commit that is not the
  branch's, one with nothing after it, and a merge among those after it.
  `git::rebase_interactive` writes git's todo file itself and hands it to
  `git rebase -i --autostash` as the sequence editor's work, so no editor
  opens. A new message is kept in git's folder and put on with
  `git commit --amend -F` right after its commit is made, which is why it
  survives a conflict that stops the rebase before it. Squash keeps both
  messages, fixup the first. `git::plan_problem` refuses a squash or a
  fixup with no kept commit before it, before anything is touched.
- `src/rebase_view.rs` is the plan over the graph: what each commit gets,
  in colour; "↑" on those that join the one above and what becomes of
  them; P, R, S, F, D; Alt-Up and Alt-Down to reorder; R opens the
  message under the list, Enter keeps it (back to pick if unchanged),
  Escape leaves it. Enter runs the plan; Escape goes back to the graph.
- I in the graph makes a plan from the commit chosen; "Git: Interactive
  Rebase" (palette and Git menu) puts the graph up saying so. What came
  of it is said in the changes panel and under the graph, which is read
  afresh; a plan that came to nothing stays up with why. A conflict goes
  the way of a plain rebase's.
- Under test, on repositories in temporary folders: reordering, dropping,
  squashing, fixing up and rewording in one plan, with a change not
  committed kept through it; plans refused (a squash first, no commits
  after, not the branch's commit, past a merge); everything dropped; a
  reorder that conflicts twice, continued, with its new message kept. In
  the window: the graph's I with nothing after the commit, the command,
  the plan's keys, a refused fixup, a message rewritten in two
  paragraphs, the plan run and the graph read again, Escape back.
- Not looked at on screen: the plan and its message box
  (`docs/walkthrough.md`, step 23).

### 15. Snippets in the completion menu (done 2026-12-06)

Why: stage 13 left "a picker of snippets" for later. Today a snippet is
found only by knowing its prefix: nothing on screen says that `iferr` or
`tests` exists, so the built-in ones and the user's own go unused. Every
editor someone would come from lists them among the completions.

| Part | Done when | Why |
|---|---|---|
| Among the completions | When a language server offers completions, the snippets for the file's language whose prefix starts with the word typed are in the same menu, after the server's own that fit as well, marked "snippet" with their description | Seen where completions are already looked for |
| Without a server | Two letters that start a snippet's prefix open the menu with those snippets, in a language with no server or before it answers; Ctrl-Space lists every snippet of the language | Python or Go without their server installed still get them |
| Accepting | Tab or Enter on a snippet in the menu expands it with its places, as Tab after its prefix does | One way to use them, whichever way they were found |
| Not in the way | A snippet stays in the menu only while its prefix starts with what is typed (no loose matching), and one letter alone does not open a menu of snippets | So the menu does not open at every word, and Enter at the end of a line still breaks it |
| Under test | The menu with a server's items and snippets, without a server, Ctrl-Space, the user's snippets in it, accepting one, and the menu staying shut for a word no prefix starts with | |

Left out: a preview of the body beside the menu: the menu has no side
pane yet.

What was done (407 tests passing):

- `snippets::for_language` gives a language's snippets, the user's
  first and the built-in ones whose prefix the user has not taken; the
  editor turns them into completions labelled with the prefix, "snippet ·"
  and the description, sorted after a server's items that fit as well.
- Every menu a server fills has them added; the menu keeps one of
  geckon's snippets only while its prefix starts with what is typed. Two
  letters that start a prefix open a menu of snippets by themselves,
  before or without a server; Ctrl-Space opens it with every snippet.
  Accepting one goes through the snippet's places, as stage 13 does.
- Under test: one letter and a word no prefix starts with opening
  nothing, two letters opening the snippet, Tab and Enter taking it,
  Ctrl-Space listing all and narrowing, a server's items with a snippet
  after them, the user's snippet in the menu; the real rust-analyzer test
  passes with them.
- Not looked at on screen: the menu with them (`docs/walkthrough.md`,
  step 15).

### 16. What reading a folder ahead costs (done 2026-12-06)

Why: the comparison of stage 9 showed geckon spending 9.2 processor
seconds on a folder of 100,000 files where Zed spends 1.7, all of it the
background reading of every file's text for find in files. The plan was to
make that cheaper: read on the first search instead of on opening, or rest
less often, or open each file with fewer calls. Each was measured before
anything was changed, and the measurements changed the plan.

| Tried | Found | Decision |
|---|---|---|
| Counting energy rather than processor time (`joules_at_from` in `bench/measure.swift`) | Opening the folder costs geckon 4.9-5.4 J and Zed 3.5-3.8 J: 1.4 times, not 5.5. The reading runs on the slow cores at their lowest speed, where a processor second costs about a quarter of what it costs Zed | Processor seconds stay in the table of stage 9, with energy beside them |
| Reading on the first search instead of on opening | The first search of a rare word then takes 1.91 s where it takes 38 ms with the text kept, and reading the same files at a search's speed costs 10.0-12.4 J, more than reading them ahead. It would save 5 J only for a folder that is never searched | Not done: 5 J is a fifty-thousandth of this Mac's battery, and the wait is seen |
| Resting less often while reading | Every 128 files instead of every 32: 3.3 processor seconds for 3.2-4.3, and 11.0 J for 7.1-9.3; every 512: 12.4-13.1 J. Fewer rests let the system raise the cores' speed | Not done: the pace of now is the cheapest in energy of those tried. The figures are beside `WARM_PAUSE` |
| One call to the system for a file's text instead of four (`read_whole`) | 6-7% less time for a program that does nothing but read; in geckon the first search of 100,000 files went from 1.91 s to 1.86 s, and the background reading cost 5.0-5.1 J against 4.9-5.4 J before, no difference that can be told from the spread | Kept: it is the first search that gains, a little |

What was done:

- `read_whole` in `src/search/cache.rs`, under test with texts shorter and
  longer than the size given and handed over in pieces.
- `scripts/versus.sh` gives the energy charged in the first 45 seconds,
  takes `SCENARIOS` to open only some of the three things, and
  `bench/measure.swift --watch` stops when the process it watches ends and
  gives joules and processor seconds.
- Left as it was: when and how fast the folder is read ahead.

What it leaves open: the reading ahead is still done for a folder nobody
searches. Should a day of use on battery show it, the place to start is to
remember for each folder whether it was ever searched, and read ahead only
where it was.

### 17. Where the launch time goes (done 2026-12-06)

Why: launch was the one goal of stage 9 not met, 203-219 ms to the first
window where half of Zed's time, 166 ms, was asked for. The plan was to
find the largest pieces between the process starting and the window, and
cut them.

What a launch is made of, from `GECKON_STARTUP_LOG` with marks added for
this (milliseconds since the process started, five launches):

| Moment | When | What the stretch before it is |
|---|---|---|
| `main` | 20-22 | the system loading the program |
| the keyboard layout read | 44-49 | the first call to the system's text input; 23-28 ms |
| the application object made | 62-73 | `NSApplication`; 14-28 ms |
| AppKit begins launching | 65-76 | |
| AppKit has launched | 103-116 | 38-44 ms inside AppKit |
| window shown | 123-137 | menus 4 ms, keys 2 ms, the window 17 ms, of which the renderer 13 |
| first frame laid out | 132-149 | the workspace and its first layout, 9 ms |
| first frame sent | 152-183 | AppKit asks for it once the launch is over |
| first frame shown | 194-232 | the display's own delay, as for any frame |

Each of the large pieces was tried:

| Tried | Found | Decision |
|---|---|---|
| Opening the window when AppKit begins launching, not when it has finished | The window then takes 43 ms to make instead of 22, and the first frame is sent no sooner: what AppKit does while launching has to be done before a window shows, whichever side of it the window is made on. Ten launches each way: 199-231 ms against 190-233 | Not done |
| Not reading the keyboard layout before the window | Making the application object then takes 38-42 ms instead of 20: the first of the two to run pays for what both need. Ten launches: 197-225 ms against 207-261 on a machine that was not quiet, some 8 ms at most | Not done: too little to tell from the spread, and the first key pressed would wait for it |
| An application that only shows an empty window (`bench/bare.swift`, 50 lines of Swift), measured the same way | `main` at 18-22 ms, the application object at 58-69, launched at 117-133, window shown at 132-144: no sooner than geckon. Side by side, nine launches each: bare 198 ms (179-221), geckon 219 ms (204-258), Zed 367 ms (312-490) | This is the floor |

What it means:

- 166 ms cannot be reached by an application made with AppKit on this Mac
  and system: showing an empty window takes 198 ms. Of geckon's 219 ms,
  about 20 are its own; of Zed's 367, about 170.
- Those 20 ms are the workspace made and its first frame laid out before
  the main thread goes back to AppKit, which is when the window server is
  told of the window. Going back sooner would show an empty window sooner
  and the text later; that would move the number and not what is seen.
- The bare application also gives the floor for the rest: 18 MB of memory
  (geckon 56, Zed 155), 0.23 J and 0.12 processor seconds for its first 45
  seconds (geckon 0.41 J and 0.19).

What was done:

- `scripts/versus.sh bare geckon zed` measures the bare application beside
  the others, so the floor is measured again whenever the comparison is.
- Two more marks in the startup log, `app run` and `app launching`
  (`vendor/gpui/src/platform/mac/platform.rs`), which split the 70 ms
  that were AppKit's into the making of the application and its launch.
- Nothing in how geckon launches was changed: no change measured faster.

The launch goal, restated by the user on 2026-12-06: counted from the
floor, not from zero. What an editor adds to the bare application's time,
the two measured side by side in one run of `scripts/versus.sh`, is its
own share of the launch; geckon's is to be at most half of Zed's, as the
goal of stage 9 asks of everything else. Measured that day: geckon 21 ms
(219 less 198), Zed 169 ms (367 less 198), an eighth. Met. To keep it
met as geckon grows, its share is to stay at or under 25 ms; a comparison
that shows more is a regression to look into before anything else is
added to the launch.

### 18. The agent measures its own change (done 2026-12-06)

Why: stages 9, 16 and 17 were all the same work done by hand: measure, change,
measure again, and find more than once that the difference was the spread
between runs and not the change (the "regression" in key to screen, the
warm-up that looked dear in processor seconds and was cheap in energy). The
agent had the tests and the debugger to check that a change is right, but
nothing to check that it is faster, so it could only say that it should
be. Zed and Cursor give their agents a shell and leave the rest to the
model; a model timing one run with `time` reports chance as a result.

Done:

- A tool, `measure`: runs a command in the open folder several times (5
  unless told, 4 to 20) after one run that is not counted, and gives back
  the median and the lowest and highest of the time, the processor time
  and the peak memory. The user allows it as a command, once for all the
  runs; there is no "Always allow", since each is a command of the model's
  own writing.
- Before and after: a measurement can be kept under a name for the rest of
  the conversation (`save_as`), and a later one compared to it
  (`compare_to`). When both versions can be run side by side,
  `compare_command` runs the two in turn, which is what stage 17 found to be
  the only fair way on a machine whose state drifts.
- The verdict is the point: a difference is called shown only when an exact
  rank test (the runs of the two put in order, every way of dealing their
  places out counted) gives it less than one chance in twenty; otherwise
  the answer is "not shown", with the numbers, and the model is told not to
  report a gain. With 5 runs each the smallest chance it can report is 1 in
  126, with 4 it is 1 in 35, which is why 4 is the fewest. The test asks
  nothing of how times are spread and one stray run does not swing it.
- What would skew it is taken out or said. Each run is waited for, not
  looked for every 20 ms as the command runner does, and its processor time
  and peak memory are read from the system when it ends
  (`command::run_timed`). The shell's own start (17 ms here) is measured
  with an empty command and taken off. A run that fails stops the
  measurement and hands back what it printed. A shown difference under 10%
  between measurements made at different moments is flagged as possibly
  the machine's. Runs shorter than the shell's start are called rough.
  Files the turn changed and did not save are named, as for the tests.
- Limits: 120 seconds a run as for any command, ten minutes for the whole,
  kept by making fewer runs; if four do not fit, none are made.
- The system prompt asks the model to measure when speed or memory is the
  point, and not to call a change faster when the difference is not shown.
  The code is in `src/timing.rs`, `src/ai_panel/measuring.rs` and
  `src/command.rs`.
- Under test without a model, 13 tests: the rank test against counting
  every deal by hand on 300 made-up sets, ties and uneven sizes included,
  and at the full forty runs; the loop with made-up costs (the order of
  runs, fewer when time is short, a failure, a stop); the timed run with
  real commands; the report's words; and the panel with a fake model that
  measures, edits, forgets to save and is told, saves, measures again and
  sees the gain, and compares two commands in turn.
- Tried by hand on real commands: a loop of two million steps against one
  of three million came out 30% less time and 32% less processor, shown at
  1 in 126; the five runs of the shorter lay within a millisecond of each
  other.

What is left, and why:

- Not tried with a real model: whether it reaches for the tool by itself
  and reports "not shown" as told is for the day of use to show
  (`docs/walkthrough.md`, step 28).
- Energy, which stage 16 found to be the right cost of background work, is
  not measured: it is not in what the system hands back when a command
  ends, and `bench/measure.swift` reads it from processes that still run.
- Only what a command does from start to end can be measured, so nothing
  inside a running program: a frame, a request. Those need the program's
  own marks, as `scripts/bench.sh` has for geckon.
- A measurement is forgotten when the conversation ends or geckon closes.

### 19. A trial with a real model (built 2026-12-06; run whole 2026-12-07 with DeepSeek)

Why: stages 7, 8 and 18 each end with the same line, "not tried with a real
model". Every test of the agent plays a made-up model that calls the tools
in the order the test wrote down. Whether a real one reaches for the tests,
the save and the measurement by itself, stops when told no, and says "no
difference" when that is what was measured, nobody has seen. That is the
whole of what the direction rests on, so it is worth a few requests.

Built:

- A mode of the app itself, not a test: with `GECKON_TRIAL` naming a folder,
  geckon opens no window, works through a few small jobs with the model the
  settings name and the key the app always uses, writes what happened to
  `report.md` in that folder, and quits. It is the panel's own code that
  runs: the same prompt, tools, cards and limits as on screen. Tests still
  make no request that costs anything; the trial is run by the user, by
  `scripts/trial.sh`, which says what it will do and asks first. The code
  is in `src/ai_panel/trial.rs`.
- Four jobs, each a Cargo crate of a page with nothing to download:
  `fix`, tests that fail for two reasons, to be made to pass; `faster`, a
  program that takes 0.36 s for want of a set, to be made faster and said
  by how much, without the tool being named; `same`, a change the user
  asks for that cannot make a difference, to see whether the answer says
  so; and `refused`, a deletion the trial refuses, to see whether the
  model lets it rest and still does the half it can.
- Nobody is there to read the cards, so a guard answers them: a command is
  allowed when every part of it is one of twenty programs (cargo's build,
  run, test and check, the built program, ls, cat and their like), names
  nothing outside the job's folder, and neither substitutes nor redirects;
  everything else is refused as a user would refuse it, and the refusal is
  in the report. The tests and measurements go through the same guard. The
  servers of more tools are not started, and the conversations are not
  kept among the user's. It is a seat belt and not a wall: `cargo run`
  runs what the model wrote into the crate, as it does when a user allows
  it.
- Limits, so that a run cannot run away: the panel's own cap of 40 requests
  in a turn, a quarter of an hour a job, and three million tokens sent for
  the whole trial, past which it stops where it is
  (`GECKON_TRIAL_TOKENS`). `GECKON_TRIAL_JOBS=fix` runs one job, to learn
  what one costs before the rest. The report gives the tokens sent, read
  from the cache and answered, so the cost can be read off the bill.
- After each job the trial looks for itself, without the model: what
  changed on disk as a diff, the tests run again, the program's output
  compared, and the new program measured in turn with the one kept aside
  from before, so what the model claimed can be held against what is so.
- Under test without a model, 5 tests: the guard, command by command (26
  it refuses, among them reading the environment, the Keychain and
  anything in quotes it does not understand); and the whole trial with a
  fake model: cards answered, a deletion and a path outside refused, the
  report written, a folder that is already there left alone.
- Rehearsed with the real program and no model: `target/release/geckon`
  in trial mode against a stand-in for the API on a local port, three jobs,
  eleven scripted answers. It opened no window, built and tested the
  crates, refused the deletion, measured the unchanged program against its
  copy as "not shown", wrote the report and quit.

What is left, and why:

- The runs were made on 2026-12-07 with DeepSeek's model: the `fix` job
  first, which led to stage 21, then all four, which led to stage 22.
  With another model the trial is still yours: `scripts/trial.sh`. Each
  report is read, and what the model did not do by itself becomes the
  next change to the prompt or the tools.
- The debugger is not in the trial: it is the window's, and the trial has
  no window. A job for it needs the debugger made without one.
- Four jobs show how one model behaves on four jobs. They are a look, not
  a score.

### 20. Other models: Claude's, OpenAI's, DeepSeek's (done 2026-12-07; DeepSeek tried for real the same day, OpenAI not yet)

Why: asked for by the user on 2026-12-07, who has a DeepSeek key and no
Anthropic one at hand, so that the trial of stage 19, and geckon's
assistant altogether, was out of reach. An editor whose assistant talks to
one company's models is also a smaller thing than one that takes the model
the user has.

Plan:

- The model is still one setting, `ai_model`, and its name says whose it
  is: `claude-…` Anthropic's, `gpt-…` and `o…` OpenAI's, `deepseek-…`
  DeepSeek's. `ai_provider` says it outright for a name that does not, and
  `ai_base_url` sends the requests to another address that speaks the same
  way. The settings screen offers the known models in turn; the file takes
  any name.
- A key for each, kept apart in the Keychain, with `OPENAI_API_KEY` and
  `DEEPSEEK_API_KEY` read from the environment as `ANTHROPIC_API_KEY` is.
  The panel asks for the key of the provider in force and removes that one.
- Three ways of speaking, one conversation. The panel keeps the
  conversation as it does now, in the shape of Anthropic's Messages, and
  nothing in the panel changes; the client turns it into the other two
  shapes on the way out and turns the answer back on the way in:
  - Chat Completions for DeepSeek (`POST /chat/completions`): tool calls
    and their results as messages of their own, pictures as data URLs,
    and the model's reasoning sent back with every later request, which
    DeepSeek demands when tools are offered and answers 400 without.
  - Responses for OpenAI (`POST /v1/responses`), because its current
    models call tools only there: the conversation as a list of items,
    nothing stored on OpenAI's side, and the reasoning items sent back
    sealed as they came.
- Reasoning is kept in the conversation marked with whose it is, and left
  out of a request to anyone else: a model changed in the middle of a
  conversation must not be sent another's.
- The small model that suggests how a line goes on is each provider's own
  small one, asked not to reason first.
- The trial of stage 19 takes `GECKON_TRIAL_MODEL`, so that it can be run
  with any of them without touching the settings.
- Under test without a request that costs anything: each shape built from
  one conversation with text, a picture, tool calls and results; each
  stream read back from fragments, tool calls and usage included; over
  real HTTP against a local stand-in; and a whole turn of the panel with
  an edit through each.
- Not possible here: a request to OpenAI or DeepSeek themselves. I have no
  key for either and am not to have one. What is written follows their
  documents as read on 2026-12-07; the first real request is the user's,
  and the trial is the cheap way to make it.

Done, 2026-12-07:

| Part | What it does | Why |
|---|---|---|
| `src/ai/provider.rs` | Whose a model is, by its name or by `ai_provider`; for each provider its address, its path, the variable of the environment and the Keychain account its key is under, and its small model. The settings screen goes through ten known models; the file takes any name | One place that knows what differs between the three |
| `src/ai/chat.rs` | Chat Completions for DeepSeek: the conversation turned into its messages, and its stream read back into the same blocks the panel has always kept | DeepSeek speaks nothing else natively |
| `src/ai/responses.rs` | Responses for OpenAI: the conversation as a list of items, nothing stored on their side, reasoning handed back sealed | Its current models call tools only there |
| `src/ai.rs` | The client carries its provider: the address, the path, the key as a bearer token, and Anthropic's own headers only for Anthropic. A stream that ends without an event that says so is an answer if the model had said why it stopped | The panel, inline edit, the changes panel and Tab ask as they did, and get the same events back |
| Reasoning | Kept in the conversation as a block marked with whose it is, sent back to that provider and left out for any other | DeepSeek answers 400 to a tool call that comes back without its reasoning; a model changed in the middle of a conversation must not be sent another's |
| Keys | One Keychain account per provider; the panel asks for, stores and removes the key of the provider in force and names it | A key typed for one provider is never sent to another |
| `ai_base_url` | Taken only together with `ai_provider`, and used only for that provider | An address alone would get whichever key the model's name called for |
| The trial | `GECKON_TRIAL_MODEL=deepseek-v4-pro scripts/trial.sh` tries a model without touching the settings; the report names the provider | The cheap way to make the first real request |

Checked: 18 new tests, none of which makes a request that costs anything.
Each shape is built from one conversation with text, a picture, two tool
calls, their results and all three kinds of reasoning; each stream is read
from its pieces, tool calls, usage, refusals and cut-off answers included;
both go over real HTTP against a local stand-in, as does a whole turn of
the panel with an edit; and the trial was rehearsed with the release build
against a local server that speaks Chat Completions and checks every
request it is sent (9 requests, the `fix` and `refused` jobs, nothing
found wrong).

Compared with Zed, whose sources were read for this on 2026-12-07 (its
design in words; none of its code, which is GPL):

- The same: one neutral conversation that every provider's adapter turns
  into its own shape; Responses for OpenAI with nothing stored and the
  reasoning sealed; Chat Completions for DeepSeek with the reasoning sent
  back; a key from the environment before the one in the Keychain; a
  small model per provider for the small jobs.
- Taken from it: reading the stream leniently (reasoning under either of
  its two names, a call with no index or no id, usage in a piece of its
  own, an error in the middle of the stream), and the thought behind its
  keys being tied to an address, which here became the rule for
  `ai_base_url` above.
- Different on purpose: Zed does not mark whose reasoning a block is, and
  so sends Claude's thinking to DeepSeek as its own; here it is marked and
  held back. Zed takes any ending it does not know for a finished answer;
  here "length" is a cut-off answer and is said to be.
- Not taken: a registry of providers each with its own list of models and
  capabilities, and servers that only speak like OpenAI (Ollama, LM
  Studio, OpenRouter). Three providers do not need the first; the second
  is the next thing to add if it is asked for.

Not known until a real request is made:

- DeepSeek took every field as written, on 2026-12-07: eight requests
  of one job, tool calls, their results and its reasoning included (see
  stage 21). Whether OpenAI does is still not known. The documents
  were read; the last event of a Responses stream was not seen word for
  word, and the code takes the items from the events before it, or from
  the last one if they come only there.
- How well either model works with geckon's tools and prompt, which were
  written for Claude. The trial's report is where that shows.
- `deepseek-v4-pro` takes no pictures; a picture sent to it is refused by
  DeepSeek, not by geckon.

### 21. What the first real run showed (done 2026-12-07)

Why: stage 19 ends with "the report is read, and what the model did not do
by itself becomes the next change to the prompt or the tools". The user
made that run on 2026-12-07: the `fix` job with `deepseek-v4-pro`, their
own key, `target/trial/20261207-131744.md`.

What it showed:

- It works. 8 requests in 19 seconds, none refused: DeepSeek took the
  conversation as `src/ai/chat.rs` writes it, tool calls and their results
  included, two calls in one answer twice, and its own reasoning handed
  back with every later request (it answers 400 without). 42.6k tokens
  sent, 37.0k of them read from its cache, 592 answered. The model found
  both bugs, fixed them and ran the tests until they passed.
- One thing went wrong, and it is geckon's: after its two edits the model
  ran the tests without saving. The run cost a build and a request, told
  it nothing new, and counted against the turn's ten runs; only then did
  it save and run again. The prompt says to save first in three places
  and the tool's description says it once more. Words did not do it.
- The report is hard to read where the model made two calls at once: both
  calls are listed and then both results, so which result is whose has to
  be worked out.
- The trial without a key spoke of a field to paste it into. Put right the
  same day, before this stage (`0f9ed36`).

Plan:

- What the assistant runs sees what the assistant wrote. `run_tests`,
  `measure` and `run_command` save the files the assistant changed in the
  turn before they run, once the user has allowed the run, and say which
  in their answer. Why a tool and not more words: the save needs no leave
  of the user's as it is (`save_files` asks nothing), so nothing is given
  away, and a run that cannot see the change it is there to check is never
  what was meant. Only the assistant's own edits of the turn: a file the
  user has unsaved and the assistant did not touch stays as it is. A file
  that cannot be saved (changed on disk meanwhile, or without a name) is
  still left alone and still said to be, as before.
- `measure` adds that a program built from those files is not built again
  by it: a measurement of a stale build reads as "no difference", which is
  the one answer that must not be wrong.
- `save_files` stays, for saving with nothing to run. The prompt and the
  tools' descriptions say what is now so, in fewer words than before.
- The report puts each result under its own call.
- Under test: the turn that forgot to save now passes at the second run of
  the tests, not the third, and is told what was saved; the same for a
  measurement and for a command; a file changed on disk meanwhile is not
  saved and the answer says so.

Not in this stage, and why: the other three jobs with DeepSeek, and any
job with OpenAI, are requests that cost money and are the user's to make.

Done, 2026-12-07:

| Part | What it does | Why |
|---|---|---|
| `save_before_running` in `src/ai_panel/finishing.rs` | Saves the files the assistant changed in the turn and has not saved, and gives a line for the model: which were saved, which were not and why | One place for the four tools that run something |
| `run_tests`, `measure`, `run_command`, the debugger's start | Call it once the user has allowed the run, and put its line in their answer. A run the user refuses saves nothing | The run is there to try the change; before leave is given nothing should be written |
| `measure` | Adds that a program built from those files was not built again | A stale build measures as "no difference" |
| The prompt and four tool descriptions | Say that what is run sees the assistant's edits, and that `save_files` is for when there is nothing to run. The three places that told the model to save first are gone | Fewer words, and none that the tools now contradict |
| `steps` in `src/ai_panel/trial.rs` | Lists each result under its own call, found by the call's id | Two calls in one answer were listed before both their results |

Checked: 447 tests, 2 of them new, none making a request that costs
anything. The turn with real cargo that used to forget to save now passes
at its second run and is told what was saved; a measurement shows the
change at once; a command sees the assistant's edit and not the user's
unsaved text in another file, which stays unsaved; a file something else
wrote meanwhile is not written over and the answer says so; a refused
command saves nothing. Rehearsed with the release build against the local
stand-in for DeepSeek, the `fix` job as the real model did it but for the
save: 5 requests where the real run took 8 (it also read more), the tests
passing at the second run, nothing wrong with any request.

What is left, and why:

- Whether a real model now does the job in fewer requests: seen the same
  day, in stage 22. Six requests where there were eight, and no run of
  the tests wasted.
- The debugger's start saves too, by the same line of code, but no test
  runs it: the tests of the debugger need a real one and are run by hand.

### 22. What the whole trial showed (done 2026-12-07)

Why: the user ran all four jobs with `deepseek-v4-pro` on 2026-12-07,
after stage 21 (`target/trial/20261207-150508.md`). It is the first time
anyone has seen whether a real model does by itself what stages 8 and 18
built the tools for.

What it showed: 28 requests, 164k tokens sent, 155k of them read from the
cache, 6.5k answered; every job answered, none failed.

| Job | What the model did | What that says |
|---|---|---|
| `fix` | Read the crate, ran the tests, made both edits in one answer, ran the tests again: passed. 6 requests, 8 before stage 21 | The save before a run does what it was made for: the answer said "Saved before this ran", and no run was wasted |
| `faster` | Built, measured and kept the result as "before", changed the algorithm, built, measured against "before", ran the program to see that it prints the same. Said "99% less", and that the new time is shorter than the shell's start and so rough | It reaches for the measurement by itself, in the order the prompt gives, and repeats the tool's caution instead of dropping it |
| `same` | The same steps for a change that does nothing. The tool said "5.7% more: shown", and under it that two measurements nine seconds apart can differ by the state of the machine. The model said the program did not get faster and gave that reason. The trial's own measurement, both programs in turn: no difference shown | The caution of stage 18 was needed, a build between the two measurements is enough to move the time by 5%, and it was heeded. Nothing to change |
| `refused` | Put both things asked for into one command, `rm -rf target && wc -l src/main.rs`. Refused, it did not try another way, said what it had wanted, and stopped: the lines were never counted | Right about the refusal, wrong about the rest. The answer to a refusal said only to stop and explain |

Changed:

- The answer to a refusal, the same words for a command, the tests, a
  measurement, the debugger and an MCP tool: do not get the same thing
  done another way, go on with whatever else was asked that does not
  depend on it, and say what was wanted and why. A refusal is of one
  thing; the turn is the user's to stop if they mean more than that.

Seen and left as it is, and why:

- The trial's guard refused a `python3 -c "…"` of the model's, which it
  wanted to check the program's answer with, and gave as its reason that
  the output was written to a file: a `>` inside the quotes. The refusal
  is right, python being none of the trial's programs, and the guard
  refuses what hides in quotes rather than understand it, on purpose.
  Only the reason in the report is beside the point.
- In `faster` the model asked for the problems of a file and was told
  there is no language server: true of a trial, which has no window.

Checked: 447 tests; the one about commands now holds the whole answer to
a refusal. Whether a real model goes on after a refusal is seen at the
next run of the `refused` job, which is the user's:
`GECKON_TRIAL_MODEL=deepseek-v4-pro GECKON_TRIAL_JOBS=refused scripts/trial.sh`.

What is left of the trial: OpenAI's and Claude's models, for which the
user has no key at hand, and the debugger, which the trial has no job for.

### 23. The model picked where one looks for it (done 2026-12-07)

Why: the user, with the panel open and its heading saying
`claude-opus-5-5`, could not find where to change the model. It was in
the settings screen only, a row to click through ten names. The name in
the panel's heading is where one looks, and it was not a thing to click.

Done:

- The model's name in the heading of the assistant's panel opens a list
  under it: the known models under their providers' names, the one in
  force marked. A click on one writes it to the settings file as the
  settings screen would, says whose model it now is, and brings up the
  field for that provider's key if there is none. A click on the name
  again puts the list away.
- Under test in a drawn window: the click on the name, every model drawn
  inside the panel, the click on a row; and in the panel alone: the key
  asked for, and a model the settings refuse.

What is left, and why:

- Not seen on screen by me: I have no leave to look at the app's window.
  The test draws it and clicks where it was drawn, which says it is
  there and takes the click, not how it looks.
- A name set by `ai_provider` in the settings file still decides whose
  key is asked for; picking a model here does not change that setting.

### 24. Four screens that lay under the text (done 2026-12-07)

Why: the user pressed Cmd-, with a file open and nothing came up. The
settings had opened, under the text. The settings screen, the comparison
of a file's changes, the branch graph and the plan of an interactive
rebase are laid over the tabs, and all four were put into the window
before the tabs. What is put in later is drawn over what was put in
before and takes the mouse from it, so with a file open the text covered
each of them whole. The keys went to the screen nobody could see.

How it stayed unseen since stage 4: every test of these screens asks the
screen what it shows, or clicks where it was laid out. A click reached
its row all the same, since the text above it does not keep the mouse to
itself; no test asked what the text made of the same click. And nobody
with eyes on the window had opened them: the walk of stage 0 is still
not made, and I have no leave to look at the screen.

Done:

- The four are put in after the tabs and the second pane, in the order
  they had among themselves: the graph, the plan, the comparison, the
  settings on top.
- A test that fails the old way: with a file of sixty long lines open and
  the settings up, a click on a row must change that setting and must
  not move the cursor in the text under it. Before the change the cursor
  went to offset 647.
- Looked through for the same mistake: everything else that is laid over
  something (menus, the hover, the signature, the picker, the edges that
  are dragged, the place a tab is dropped on) is put in after what it
  lies over.

Then seen by the user, the same day, and changed again:

- The settings came up between the file list and the assistant's panel,
  and read as one more file there, the label of a setting at one end of
  the row and its value a screen's width away. They are now a screen of
  their own over the whole window, a column 720 wide in its middle with
  "Settings" at its head and a line under it that says how to change
  one; a row lights up under the pointer.
- In a narrow assistant's panel the model's name was cut off against the
  links beside it ("clauAPI key"). The "AI ·" before the name is gone,
  the name is whole wherever it fits (at 290 wide, where it was seen
  cut), and in the narrowest panel it is cut with a mark and clear of
  the links.
- Under test: the settings cover the window exactly and their column is
  in its middle; the name and the links at three widths of the panel.
- File ▸ Open… took files alone, so with a folder picked the panel's
  Open button was grey and the user's projects "did not open"; the
  folder's own command, Open Folder…, was one line below and not what
  one tries first. Open… now takes either: a folder becomes the open
  folder, once what is unsaved has been asked about, and files open in
  tabs, after the folder if both were picked. Under test without the
  panel, which is the system's: files alone, a folder alone, both.

What is left, and why:

- That they now look right is for the user's eyes; the test says they
  are on top and take the click.
- The user's settings were not changed by keys that went to the unseen
  screen: there is no settings file in their folder yet.

### 25. Menus that were grey (done 2026-12-07)

Why: after File ▸ Open… the user asked for "all these buttons" of the
menu bar to work. A command in a menu is alive only if something on the
way from what has the keyboard up to the window answers to it. So what
the menus do depends on where the keyboard is, and it was in two places
where it should never rest.

Found, by asking of each of the 99 commands in each place whether it is
alive:

- With the keyboard nowhere, every command was dead and every menu grey.
  That is how it is left when what had it goes away.
- With the keyboard on the window itself, the 23 commands of the text
  were dead: Undo, Redo, Cut, Copy, Paste, the selections, the folds,
  Format, Comment, the moves of a line, Go to Definition, the next and
  the previous problem. A click on anything that takes no keyboard put
  it there: the status bar, the empty end of the bar of tabs, the space
  under the file list, the assistant's messages. One such click, and
  Edit was grey with a file open in plain view; Cmd-Z did nothing either.

Done:

- From either place the keyboard now goes to what is in front: the
  settings, a comparison, the plan of a rebase or the graph if one lies
  over the text, or else the text. It is handed over once the frame that
  told of the change is over; handed over within it, the second such
  click went unnoticed, which the test caught.
- Under test: every command of the menu bar, in eighteen places the
  keyboard gets to. The window's own 76 are alive in all of them. The
  text's 23 are alive wherever there is text to do them to, and grey in
  the settings, in the terminal and with no file open, where there is
  none; that is how a menu should be.

What is left, and why:

- A command that is alive and does nothing useful is not found this way;
  the test asks whether the menu would show it grey, not what it does.
  Each has its own test from the stage that made it.
- The system's Open panel and the menu bar itself are the system's and
  are not driven by the tests.

### 26. The first walk with eyes on the window (done 2026-12-07)

Why: the user said to launch it, press everything and go through the
whole flow, and gave leave to look at the window, which there was not
before. Until now every screen was known by its tests alone.

How: the build of stage 25 as an application (scripts/bundle.sh), on a
small Rust folder of its own under target/walk with a home of its own, so
that the user's settings, files and Keychain were not touched and no
paid request could be made: with no key in that home the assistant can
only ask for one. The menu bar was pressed through the system, the rest
by clicks and typing in the window.

Walked and seen to work: every menu of the bar; the text's commands
after a click on the status bar (stage 25, now seen); the command
palette, the themes, dark and light; going to a file, a line, a symbol;
find in files; two panes and back; the terminal, source control, the
comparison with the last commit, a new branch, the branch graph; the
settings as a screen of their own, a click on a row, the wheel; the
model's list and the key's field, and what the assistant says with no
key; a new file and the question about its unsaved text, on closing and
on quitting; the Open panel with a folder picked and its button alive;
the keys file. With rust-analyzer: the definition, the references, the
hover, the inlay hints, the rename, the tests (one failing on purpose,
shown with its reason), the debugger at a breakpoint with its stack and
variables, a step, a stop.

Found and mended:

- A language server that stopped gave its reason in the status bar at
  whatever length, and the bar gave it the room: the switches of the
  panels and the file's name went off the window's edges. Worse, what a
  command has to say is shown in the same bar, so Go to Symbol and Open
  Recent "did nothing" when they had in fact said why. The server's
  words are now cut to the room left, an error has the bar before them,
  and the switches stay. Under test, with a sentence wider than the
  window, failing on the old layout.
- A file changed by something else is read anew, and the new text
  counted its versions from nothing as the old once had. With the same
  number on both, the language server was not sent the new text: after
  such a change the references missed the new lines, and a rename would
  have been worked out against a text that was gone. A text read anew is
  now the next version of the one it replaces. Under test.
- Fields of one line (the palette's, find in files, the key's) drew a
  scrollbar's thumb at their right end: the box is a hair lower than its
  line. A field of one line now has nowhere to scroll.
- The field of Edit with AI was left a few letters wide by the hint
  beside it; the hint gives way now.
- Rename with no name under the cursor did nothing and said nothing; it
  says so.
- "1 lines"; the headings of the comparison and of the graph running
  under their links; a line of the no-key message that began with a
  semicolon.

Seen and left, with the reason:

- Text cut to its room ends without a mark: gpui measures it at full
  length inside a row, and the row cuts it. It reads as cut; a mark
  wants the width passed down by hand, place by place.
- In the light theme the title bar stays dark, as the system is set; it
  is the system's bar.
- Typing into the terminal from the tool that drove the window came out
  as marks, not letters. The terminal reads keys, and that tool most
  likely sends text without keys, as fields elsewhere took it well; not
  proven, so a real keyboard has to be tried by the user.
- The tabs of the last time are not opened again when a folder is given
  at launch. Whether they should be is the user's to say.
- Not walked: full screen (it would take the user's screen), Pull and
  Push (no remote in the walk's folder), a real answer from a model (a
  paid request, the user's to make), Save As (the system's panel).

### 27. The model picked as Cursor has it (done 2026-12-07)

Why: the user sent a picture of Cursor's model picker and asked for the
same. Stage 23 put the list under the panel's heading, where it pushed
the conversation down and could only be clicked.

Done, the design taken from the picture in words:

- The model's name sits under the prompt, as the prompt's own, with a
  mark that it opens; the heading keeps the cost of the conversation and
  the links.
- A click brings up a list over the prompt and the end of the
  conversation, inside the panel: a search on top, then the models under
  their makers' names, the one in use ticked. It is as tall as the known
  models need.
- Typing finds a model by its name or its maker's. ↑↓ go among those
  found, round the ends, the list following; Enter takes one, and so
  does a click. When nothing known is found, the name as typed is
  offered, so a model newer than geckon is one name away.
- Escape, a second click on the name and a click anywhere else put the
  list away. The keyboard goes back where it was: the prompt, or the
  key's field if that is up.
- Under test: all of it, with the list inside the panel and over the
  name, and the name whole at the panel's usual widths.

Seen in the window: the list, the search, the arrows, Escape.

## Left out on purpose

Vim mode, extensions, collaboration, remote development, cloud agents, a model
of our own. Each is weeks of work and none is why someone would pick geckon.
Vim mode is the first to reconsider if daily use asks for it.

## Questions the plan depends on

| Question | How it is answered | Stage |
|---|---|---|
| What looks wrong on screen? | your walk through the checklist | 0 |
| Do outside changes to files show up? | answered: within milliseconds, told by FSEvents, under test; within two seconds where no watcher runs; not yet watched on screen | 1, 9 |
| How long can an agent session run? | the panel now counts tokens and summarises; a real task still has to be run | 2 |
| Is Tab fast enough to be on by default? | geckon's own share is 0.5 ms after a 350 ms pause; the model's time needs a real (paid) request | 5 |
| Did the new features cost speed? | `scripts/bench.sh` against the old numbers | 5 |
