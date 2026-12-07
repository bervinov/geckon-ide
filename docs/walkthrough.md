# A walk through geckon on screen

About 30 minutes. Every automated check reads geckon's state; none looks at
pixels. This walk is for what only eyes find: text cut off, things that
overlap, colours that cannot be read, focus that goes somewhere odd, a
flicker, a pause.

Before you start:

- Build the app: `scripts/bundle.sh`, then open `dist/Geckon Code.app`.
- Make a scratch copy to break things in, so that nothing here touches real
  work: `git clone . /tmp/geckon-walk` (or any folder of your own).
- Keep a note open. For each thing that looks wrong, write the step number,
  what you saw and, if you can, take a screenshot (Cmd-Shift-4). Rough is fine.

Each step says what to do, then what to look at. Keys are the defaults.

## 1. First look (3 min)

1. Open geckon with no folder. **Look:** the start screen. Is every line
   readable, are the keys shown next to each thing right, is anything cut off
   at the window's edge? Make the window narrow, then wide.
2. Cmd-Shift-O and open `/tmp/geckon-walk`. **Look:** the file
   tree, the empty editor area, the status bar. Anything misaligned?
3. Cmd-Shift-P, type `theme`, choose Switch Theme, and go down the list of
   32 with the arrows: each shows as you reach it. **Look:** does any text
   become hard to read in one of them? Panels that keep the old colour?
   Which do you like, and which would you drop? Escape puts back the one
   there was.

## 2. Editing (6 min)

4. Cmd-P, open `src/workspace.rs` (7,000 lines). **Look:** how long it takes
   to appear, the colours, the line numbers, the sticky header at the top as
   you scroll.
5. Scroll fast with the trackpad top to bottom and back. **Look:** stutter,
   blank frames, the scrollbar.
6. Type a few lines, Cmd-D a word a few times, type over all the cursors.
   **Look:** do all cursors blink and move together, is the selection colour
   visible?
7. Cmd-Alt-[ to fold a function, Cmd-Alt-] to unfold. **Look:** the fold
   marker in the gutter, what the folded line shows.
8. Cmd-F, search `fn `; then Cmd-Alt-F. **Look:** the find bar over the
   text, the match highlights, the count.
9. Alt-Z for line wrap, Cmd-= three times, Cmd-0. **Look:** wrapped lines,
   the gutter at a bigger size.
10. Cmd-\ to move the tab to a second pane. **Look:** both panes, the divider,
    which one shows as focused.

## 3. Language features (4 min)

11. In a Rust file, hover a function name and wait; Cmd-I. **Look:** the
    popup's size, its text, whether it covers what you are reading.
12. Type `self.` somewhere and wait. **Look:** the completion list, the item
    details, the selection.
13. Break something on purpose (delete a `;`). **Look:** the squiggle, F8 to
    jump to it, Cmd-Shift-M for the problems panel.
14. Cmd-. on the problem. **Look:** the quick fix list. Then, with the
    problem still there, Cmd-Shift-T. **Look:** the Tests panel counting
    the seconds while cargo builds, the compiler's error listed with its
    place, the "Tests" switch in the status bar; a click on the error.
    Mend it, put the cursor in a test and Cmd-Alt-T. **Look:** that test
    alone runs; "Run again" in the panel. If a Go module or a Node project
    with `node --test` or Jest is at hand, open it and do the same: a
    failure listed with its line, Cmd-Alt-T inside a `func TestX` or an
    `it("…")`.
15. In a Rust file, on an empty line inside a function, type `for` and Tab.
    **Look:** `item` selected; type a name, Tab to `items`, Tab again to the
    body; the cursor and the selection at each place. In a Go file, `for`
    and Tab, then type over `i`: **look** that all three `i` change at once.
    Then Cmd-Shift-P, "Open Snippets", add one from the file's example and
    save: **look** that it works at once, and that a slip in the file is
    named in the status bar.
    On an empty line, Ctrl-Space. **Look:** the snippets in the menu, each
    marked "snippet" with what it is for; type `fo` in a Rust file and see
    them after rust-analyzer's own.

## 4. Git (6 min, in the scratch copy)

16. Change two files and save. **Look:** the marks in the gutter, in the file
    tree, in the tab titles.
17. Ctrl-Shift-G. **Look:** the changes panel; open a file's diff from it.
    Is the side-by-side view readable, are the colours of added and removed
    lines clear?
18. In the diff, F7 to the next change, Cmd-Alt-Z to revert one. **Look:**
    what moves, where the focus ends up.
19. Commit one file from the panel. **Look:** the commit message box, what
    the panel says afterwards.
20. Cmd-Shift-P, "Git: Branch History", then "Git: File History". **Look:**
    the list, opening a commit from it.
21. Make a conflict: in a terminal in the scratch copy,
    `git checkout -b other`, change line 1 of `ROADMAP.md`, commit,
    `git checkout -` and change the same line differently, commit,
    `git merge other`. Back in geckon, open the file. **Look:** the two sides
    tinted, the links in the status bar; take ours, theirs, both.
22. Ctrl-Alt-G (or Git ▸ Branch Graph). **Look:** a lane for each branch,
    the dots, the curves where `other` parts and is merged, the names at
    their commits; the folder's own commit picked. Enter on a commit lists
    its files. Then make a branch that is behind: in the terminal,
    `git checkout -b late HEAD~2`, change a line, commit. In the graph,
    move to the branch you came from and press R. **Look:** the note under
    the heading, the graph read again as one line; and, if you made it
    conflict, "rebasing" in the changes panel, "Take the base" and "Take
    yours" in the status bar, then Git ▸ Continue Rebase.
23. Git ▸ Interactive Rebase…, then a commit three or four below the top
    and I. **Look:** the plan over the graph, oldest first; F on a commit
    and the "↑" that says it joins the one above; Alt-↑ moving a commit;
    R and the message box under the list (Shift-Enter for a new line,
    Enter to keep it); D dimming a commit. Enter. **Look:** the graph again
    with the note, and `git log` in the terminal as you planned it.

## 5. Assistant (5 min; costs a few cents of API use)

24. Cmd-L. **Look:** the panel, where the key goes if it is not set, and
    whose key it asks for: the provider's of the model in force. Click the
    model's name under the prompt. **Look:** a list over the prompt with a
    search on top and Claude's, GPT's and DeepSeek's models under their
    makers' names, the one in force ticked. Type `gpt`, ↓, Enter: the model
    changes, the panel says so and asks for that provider's key if there
    is none. Escape and a click elsewhere put the list away.
25. Ask it to add a comment to two files. **Look:** the cards for each edit,
    the "Review changes" link; Cmd-Shift-R and go through the review with
    `y`, `u`, `]`.
26. Select a few lines, Cmd-K, ask for a change. **Look:** the inline box and
    the result.
27. Type slowly in a file and pause. **Look:** the grey Tab suggestion, its
    position, Tab to take it.
28. Ask it to time a command twice and compare, for example `sleep 0.2`
    against `sleep 0.1`. **Look:** the card that asks ("Time this command?",
    with no "Always allow"), what it says while it runs, the three lines of
    numbers after, and whether its answer repeats them rightly.

## 6. The rest (4 min)

29. Ctrl-` for the terminal; run `ls -la` and `top`, then q. **Look:**
    colours, the cursor, resizing the panel.
30. Cmd-Shift-D, F5 on a small Rust program with a breakpoint (F9).
    **Look:** the debug panel, the current line, variables.
31. Cmd-, for settings; change two settings with the keyboard. **Look:**
    the rows, the descriptions, Esc back.
32. Quit with an unsaved file, open again. **Look:** what geckon says, the
    text that comes back.

## What to send back

The list from your note, worst first. Three words a line is enough; I will
ask about what I cannot place.
