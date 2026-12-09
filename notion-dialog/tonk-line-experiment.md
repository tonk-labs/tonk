# Experiment: the Tonk line, through the handoff loop

Decided 2026-12-09 (Jack), after the stand-up: test the loop on a coding
task, not text-only knowledge work. The task is Gooey's Tonk line
(tonk-labs/gooey@443c19a, `in-browser/SPACE.md`): in a browser, Tonk's line
runs under a space instead of the FAB floating over it.

## Status

2026-12-09: steps 1 and 2 done. The workspace is the one imported on
2026-12-08 (it keeps that day's members and Sign-in triage boards), with
Gooey at 443c19a plus "FABB, never FAB" added; it lives in thread storage,
not the repository. The "Tonk line" board is seeded. Next: Jack connects
his agent and iterates on the board (step 4).

## Steps

1. **Corpus.** A fresh workspace holds the Tonk team space (the 2026-12-08
   export, through `experiments/tonk_import.py`) and the Gooey repository
   (`experiments/gooey_import.py`: one page per Markdown file, one HTML page
   per screen, in the repository's folder tree).
2. **Ship on boards.** `ship` marks a section of a board as the spec
   and records who shipped it, when, and the board's version. `get_handoff`
   returns the spec first, then the rest of the board by distance, cards
   resolved to what they show. `submit_return` places the agent's return
   beside the spec.
3. **The board.** "Tonk line": cards for SPACE.md, screens/space.html,
   HUB.md and the root rules; notes on what goes (the FAB, its actions move
   to the hub) and what is open.
4. **Iterate.** Jack's Claude Code, connected as an agent, reads the board,
   writes back what it understood and which code it found, and makes mocks
   on the board until the team is happy.
5. **Ship.** The agent implements the line in its own worktree of the tonk
   repository, off `main`, and returns with before and after screenshots and
   a pull request.

## What to record

- Whether the spec on the board was enough, or had to be rewritten as a
  prompt.
- What the agent read outside the board.
- How long the return is, and whether we acted on it.
- Whether the result is acceptable without re-explaining context in chat.
