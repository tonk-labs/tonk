# Tutorial: the loop

## Work in an existing space

Start from the user's task and read `tonk space agents get` for any shared
space instructions. Run `tonk show` once for the schema if you do not
already know the relevant concept. Then inspect only what that task needs:
`tonk show <concept> <entity>` for a known instance, or `tonk query <concept>`
to find it. Narrow reads with `--where 'title=Draft launch email'` or
`--where done=false`; repeated filters are ANDed. These filters currently
support text and boolean fields, and many-valued fields match a particular
value. All matching rows are returned, so resolve ambiguous matches before
choosing an entity to update.

Once you know the target and fields, make the requested change. A write receipt
with `verification: verified` confirms the requested fields through a fresh
local read; no additional `show` is needed for that check. If verification fails,
inspect the entity with `tonk show <concept> <entity>` rather than repeating the
write. UI changes still need rendering. A space with no shared instructions is
normal; continue with the task without creating instructions.

Do not query every concept, enumerate all views, or read every guide before
starting. Expand discovery only to answer a specific question blocking the
task. Use `tonk show <name>` for a particular concept or view, and
`tonk help <command>` or `tonk help <guide>` when you need that reference.
Use `tonk status` if the selected space or connection state is unclear.

The `tonk show` overview lists application concepts with short typed fields;
`?` means optional and `[]` means many. Use `tonk show --all` to include runtime
concepts and expand the overview, or `tonk show --notation` for the full schema
export. `tonk show --json` returns the complete structured concept list.

`tonk assert ... --json` returns a `tonk.assert.v1` receipt with `committed`,
`changed`, `dryRun`, revisions, claim count, entity, `verification` and `sync`.
Asserting values the space already holds is a no-op: it returns the existing
entity with `changed: false`, and the text receipt says `unchanged`. Verification
is local: `verified`, `not-matched`, `failed`, or `not-run` for a dry run. Remote
push is reported separately as `pushed`, `failed`, `no-upstream`, `disabled`, or
`not-committed`. If push failed, the local write is still saved; retry `tonk push`,
not the write. A schema field named `json` keeps its field meaning, as with the
other dynamic assert flags.

## Build a new model when the task needs one

Use `tonk show` to look for a suitable relation first. In a practice space,
save this as `tasks.clj` and run `tonk eval --dry-run tasks.clj` to inspect it.
Run `tonk eval tasks.clj` once when ready to write.

```clj
(concept :task/title :the demo.task/title :as text)
(assert (task:guide :task/title "Write the guide"))
(concept :task/line :the demo.task.title.view/ui :as {:html any})
(view/html (?task :task/line [:li ?title])
  (?task :task/title ?title))
(concept :task/list :the demo.task.title.view/directory :as {:html any})
(view/html (app:tasks :task/list [:ul ... (distinct ?line)])
  (?task :task/line {:html ?line}))
(select (app:tasks :task/list ?list))
```

Look for the title in the returned list, then open `/task/title` in the space:
the page draws the list, because it is stored as the `directory` view of
`demo.task/title`. See `tonk help views`. The list groups identical lines.
To distinguish tasks with the same title, include each task's identity in
the line. See `tonk help events` for a button that does this. Check the page
in the host before replacing any existing home. See `tonk help routes`.

Use `tonk join <tool-link>` to connect to another space. Treat the link as a secret.
