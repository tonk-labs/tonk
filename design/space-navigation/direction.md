# Direction

Decision: how a person inside a space learns where they are and moves to the
rest of it, for: [the problem](../space-navigation.md#problem).

| criterion \ approach | Status quo: FAB, no location | Tray: strip + sheet, one document at a time | Outline: persistent rail of the directory |
|---|---|---|---|
| says which space and place this is | 🔴 the FAB names the space; nothing names the route | the strip names the space and the open document with its group | the rail marks the current entry among all of them |
| reaching another place in the space | 🔴 back to the hub, or a typed path | one click to open the sheet, one to choose | 🟢 one click; the rest stays visible |
| room left for the view | 🟢 whole viewport, bar floats | 44px strip | 🟡 256px rail on wide screens; folds to the strip |
| fits views that are full-page apps | the bar overlaps them | 🟢 a thin strip, like a browser's | 🟡 every view becomes "content beside a sidebar" |
| fits a space that is one connected thing | 🔴 | 🟡 each document reads as separate | 🟢 the structure is always in view |
| sharing, members, sync, agent, Cmd+K | 🟢 all in the FAB | 🔴 gone with the FAB; where do they go? | 🔴 same |
| what the directory lists | — | the hub's `<space-directory>`, same list | same |
| how many documents scale | — | 🟢 a sheet scrolls | 🟡 long lists push groups out of view; needs folding? |

Open questions (`?`):

- ? Where do share, members, sync status, connect an agent and the command
  palette live once the FAB is gone? The strip's end, the hub only, or a
  menu on the space name?
- ? Should the directory be authored per space (an outline the space
  declares) rather than derived from routes, for spaces that are one unit?
- ? Does a third column come out of this: the tray's strip on full-page
  views and the outline on document-like ones, chosen by the route?
