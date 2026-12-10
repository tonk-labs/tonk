# Design

How we get from a complaint, a bug or a feature request to a problem worth
solving and an approach worth building, with the reasons written down.
Each topic is one file, `<topic>.md`: the top story, with its title,
description, problem and approach, and the phase it is in. Its working
material sits beside it in `<topic>/`. The
[`design` skill](../.claude/skills/design/SKILL.md) is how a topic is run;
the practice is Rich Hickey's
[Design in Practice](https://github.com/matthiasn/talk-transcripts/blob/master/Hickey_Rich/DesignInPractice.md).

A design topic decides what is worth building. A
[research](../research/README.md) topic measures a question a design topic
could not settle by reasoning; the two link to each other.

## Layout

```
design/
  README.md                 this index: every topic, with its phase
  <topic>.md                the top story: title, description, problem,
                            approach, and the phase it is in
  <topic>/
    journal.md              reflective inquiry, kept current, then an entry
                            per sitting, newest last
    claims.md               the claims ledger: what the topic rests on, each
                            a fact with evidence, a hypothesis with its test,
                            or an opinion with its owner
    glossary.md             terms the topic needs, defined once
    use-cases.md            what the user could accomplish were the problem
                            solved; How filled in the Design phase
    direction.md            the strategy decision matrix
    design-<decision>.md    one implementation decision matrix per decision
    diagrams/               of the problem first, then of the solution
```

## Phases

Every topic states one, at the top of its file:

- **Describing:** writing down the situation, without saying what the
  problem is.
- **Diagnosing:** from symptoms, or from a feature, to the cause.
- **Delimiting:** stating the problem succinctly, and its scope.
- **Directing:** use cases, approaches, a strategy decision matrix, a
  chosen direction.
- **Designing:** implementation decisions, each with its own matrix.
- **Building:** decided and being built; design continues as
  implementation decisions come up.
- **Landed:** merged. Terms that outlive the topic move to
  `docs/glossary.md`.
- **Dropped:** decided not to do, with why.

Backtracking moves a topic to an earlier phase and says so in its journal.

## Topics

- [Agents running the CLI on one space at once fail one another's writes](concurrent-cli-writers.md):
  **Building** (the queue; the daemon is still being designed). A queue per branch for every local writer, now; then a
  daemon that stays up for a while, keeps caches warm and syncs in the
  background. Measured against retry, backoff, hybrid, age priority and
  writer branches.
- [Inside a space, people cannot tell where they are or reach the rest of it](space-navigation.md):
  **Directing**. The FAB removed from spaces; a tray and an outline over
  the hub's space directory, behind one switch, to compare.

- [A team cannot point its agent at what it worked out, or trace what the agent changed](agent-handoff-workspace.md):
  **Building** (sign-in and members built; hosting and shipping next). notion-dialog with members:
  one hosted server writing through a session key per person and per
  connected agent, so history attributes every change; a drafting table as
  the live entry point an agent is linked to; ship as a fact on the table.
