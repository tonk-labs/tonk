# Inside a space, people cannot tell where they are or reach the rest of it

**Phase: Directing** (two approaches built as a switchable prototype to compare).

## Description

PR #1394 gives each space in the hub a directory: its literal routes, the
titled documents under each entity route, and published models under More
views. Jack (2026-12-02) reports that this removes the need for navigation
inside a space to find its views, but that opening one lands on that view
alone, with no surrounding context, which he finds confusing. He asks to
remove the floating action bar (FAB) inside spaces entirely, and to explore
a navigational primitive, such as an outline, that tells a person where they
are in a space. He names two framings to explore:

- **Tray.** A space is a container of separate documents (its roots and
  views); you open one at a time and go back.
- **Unit.** A space is one thing with places in it, and you move between
  them inside the space rather than opening each atomically.

What the code does today: the space chrome (`tonk:space/chrome` in
`profile.yaml`) mounts a nested `<tonk-site>` for the space and a
`<tonk-fab>` over it. The FAB carries the space name, sync status, share,
members, agent connection, the space switcher and the command palette
(Cmd/Ctrl+K). Nothing in the chrome names the current route.

## Problem

A person inside a space sees only the view its current path routes to.
Nothing on the page says which space it belongs to, where that view sits
among the space's other routes and documents, or how to reach them, so
moving within a space means going back to the hub's directory or knowing
the paths.

## Approach

Not decided. A prototype on `explore-space-navigation` puts both framings
behind one switch (the mode button in the navigation, kept per device):

- **Tray**: a strip on top names the space and the open document (with its
  group); the space name opens a sheet listing the directory.
- **Outline**: a rail down the side lists the whole directory with the
  current place marked; it folds to the strip, and on narrow screens it is
  the strip with the rail as a drawer.

Both read the same `<space-directory>` element the hub row uses, so the
hub and the space show one list. See [direction](space-navigation/direction.md).
