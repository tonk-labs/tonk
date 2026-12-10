# Journal

|  | Understanding | Activity |
|---|---|---|
| **Status** | Inside a space, nothing names the current place or reaches the others. The hub's directory (PR #1394) already enumerates a space's places. Both framings work as a prototype over that one list. | Directing: two approaches built behind one switch on `explore-space-navigation`. |
| **Agenda** | Where the FAB's acts (share, members, sync, agent, Cmd+K) go. Whether a derived directory is enough for a space that is one unit, or it needs an authored outline. | Use both modes on real spaces (notebook, workshop) and fill the `?` cells in [direction](direction.md). |

## 2026-12-02, Directing: a tray and an outline over the hub's directory

**Asked.** Jack: remove the FAB inside spaces; explore a navigational
primitive that shows where you are, as a tray of separate documents and as
one unit with places in it.

**Learned.**
- The FAB is the only in-space chrome. It also hosts the command palette, so
  removing it removes Cmd/Ctrl+K inside spaces (fact: `command-palette`
  sets `commanding` on its `tonk-fab` ancestor, `profile.yaml`).
- The hub's directory code was inside `space-links`. Moved into its own
  `<space-directory>` element so the hub row and the space read one list.
- Guest frames have an opaque origin: `localStorage` throws. The mode is
  kept on the profile (`xyz.tonk.hub/space-nav`), as the hub's sort is.
- The directory leaves out `/` (it is not a literal path segment); the
  space's own navigation adds Home first.

**Decided.** Not decided. Both modes stay behind the switch until they have
been used on spaces with real documents.
