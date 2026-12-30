# tonk-render

A page of a space drawn as HTML text, without a browser. `tonk render` prints
one, and the worker reads a space's outline for an agent with it.

A route, `entity@model!view`, names what to draw: one entity or all of them, a
concept, and which of its views. `render` answers with the page's text, every
`tonk-display` in it drawn in its place. `outline` answers with the same
displays as a tree, each with the route that draws it alone.

A view is found and drawn by `tonk_document::drawing`, which also draws the
page in a browser: the first operations it sends are applied here to a tree of
nodes, and dialog's own writer says how each node is written. Nothing here
reads a view's markup.

Where a display is read from is the `Host`'s to say. A display that names a
branch in `:with` is read there, and those in it as well.
