# Spaces

A space is a named, synced store of facts. By default its site data lives in
Tonk's central space store; a directory binding only selects it and stores no
facts. `tonk space new <name> --site <path>` is the explicit exception: it
creates or adopts site data at that path.

Resolution order is `--space <name>`, then `TONK_SPACE`, then the nearest
directory binding created by `tonk space use <name>`. There is no global
fallback. In automation, pin the space per process or bind a dedicated working
directory once.

`tonk space` lists registered spaces and marks the active one. `tonk space
use <name>` binds the current directory and its descendants. `tonk space
unbind` removes an exact binding; run it from the bound directory or pass its
absolute path.

To access an existing browser space, run `tonk join <invite-link>`. The
link carries a reusable invitation key and scoped grants, so keep it private.
Import works after the browser closes, without CLI account login. Resume an
interrupted import with `tonk --space <name> join`.

The space listing reports local roster facts only. Remote authority is checked
when a sync operation uses it; removing or losing access keeps aliases,
downloaded data and unsynced edits.

In the browser a space's pages live under `/space/<space>/`: `/` is its
home, `/<model>` a model's directory, and a path a route claims renders
that route's page (`tonk help routes`).

Account management belongs in the Tonk UI. Existing replicas and credentials
remain on disk; importing an invitation does not sign into an account, move
ownership or transfer local edits into the newly connected replica. CLI-created
spaces remain local until an authorized remote is configured.

## Renaming a space

Read the stored names and match the authorized space DID.

```clj
(select (:memory claim-one {:the :xyz.tonk.repo/name :of ?repo :is ?name}))
```

The worker command takes the space and the new name. It updates the
space and its label in the account directory. It refuses another space
when called from a content branch. The older rule with `:subject` changed
the space alone. This example has been checked as notation and has not
yet been run against the worker.

<!-- tested-example: rename-space -->
```clj
(concept :tonk/rename-repository :the xyz.tonk/rename-repository :as {:name text :space entity})
(:tonk/rename-repository! {:space urn:example:authorized-space :name "New space name"})
```

Use this only with permission to rename the space. Replace the example entity
with the exact space DID. Read the space name again and check the picker
after its catalog refreshes. A successful content write alone cannot prove
the directory changed. If the reply was lost, query before taking any action.
