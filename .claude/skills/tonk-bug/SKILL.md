---
name: tonk-bug
description: Submit (and query/update) a bug in a tonk space using the `tonk` CLI and Dialog 0.6 notation. Use whenever asked to file, report, triage, or list bugs in a tonk repo. Covers the `bug` concept schema, value conventions, the next-ident lookup, and the create/retract notation that actually works against this CLI.
allowed-tools: Read, Bash(tonk:*), Bash, Glob, Grep
---

# Submitting bugs to a Tonk space

Check `tonk status` and `tonk show`. Verify that the selected space uses
these relations. Save a block as `bug.clj` and use `tonk eval --dry-run bug.clj`
to preview it. `--no-sync` still permits a local commit.

| field      | type           | convention                                   |
|------------|----------------|----------------------------------------------|
| `ident`    | text           | `"BUG-N"` — N is the next integer            |
| `title`    | text           | short summary                                |
| `detail`   | text           | full description, repro steps, hypotheses    |
| `priority` | text           | `low` \| `medium` \| `high`                  |
| `status`   | text           | `triage` \| `todo` \| `done` \| `canceled`   |
| `ordering` | integer  | numeric, matches N (e.g. `15`)               |
| `assignee` | text           | a `did:key:…` or empty string `""`           |

## Choose a number

```clj
(concept :bug/ordering :the squash.bug/ordering :as integer)
(concept :bug/ident :the squash.bug/ident :as text)
(select (?bug :bug/ordering ?n :bug/ident (option ?ident)))
(select (?bug :bug/ident ?ident))
```

Take the greatest ordering across the complete result and add one. Check
that the corresponding ident is free, including bugs without an ordering.
The read does not reserve a number. If another writer took it, resolve the
collision before submitting.

## Submit

Replace the sample subject with a fresh URI and set both numbers. Use
`tonk eval bug.clj` once. Read the bug back before considering a retry.

```clj
(concept :bug/ident :the squash.bug/ident :as text)
(concept :bug/title :the squash.bug/title :as text)
(concept :bug/detail :the squash.bug/detail :as text)
(concept :bug/priority :the squash.bug/priority :as text)
(concept :bug/status :the squash.bug/status :as text)
(concept :bug/ordering :the squash.bug/ordering :as integer)
(concept :bug/assignee :the squash.bug/assignee :as text)
(assert (urn:example:bug:15 :bug/ident "BUG-15" :bug/ordering 15
         :bug/title "Empty list after refresh"
         :bug/detail "Add a row, reload and observe that the list is empty."
         :bug/priority "medium" :bug/status "triage" :bug/assignee ""))
```

## Look up the subject and list triage bugs

```clj
(concept :bug/ident :the squash.bug/ident :as text)
(concept :bug/title :the squash.bug/title :as text)
(concept :bug/status :the squash.bug/status :as text)
(select (?bug :bug/ident "BUG-15" :bug/title (option ?title)))
(select (?bug :bug/status "triage" :bug/ident (option ?ident)))
```

Use the returned subject for edits. Resolve duplicates before writing.

## Resolve the assignee

```clj
(concept :person/name :the squash.person/name :as text)
(select (?person :person/name "Irakli Gozalishvili"))
```

Check the display name and use the person's DID as quoted text for the
assignee. A device identity or replica handle identifies something else.
Leave an unassigned bug's assignee as the empty string.

## Update or retract

Change just the requested field on the confirmed subject.

```clj
(concept :bug/status :the squash.bug/status :as text)
(assert (urn:example:bug:15 :bug/status "todo"))
```

To remove an erroneous priority, confirm the current value first. This
retracts one fact and leaves the rest of the bug in place.

```clj
(concept :bug/priority :the squash.bug/priority :as text)
(retract (urn:example:bug:15 :bug/priority "medium"))
```

## Extend the schema only when requested

Use an entity for a reference to another bug. The star keeps other dependencies.

```clj
(concept :bug/dependency :the squash.bug/dependency :as entity)
(assert (urn:example:bug:15 :bug/dependency* urn:example:bug:12))
(select (?bug :bug/dependency* ?other))
```
