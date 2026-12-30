; Pages by address: what a router reads and writes, and the form a page is
; written in.

; A path that leads to a page, said of the page's name: what the router reads.
; One flat list: `:notes` and `?id` are each what stands between two slashes, a
; variable with a type takes a whole value of it, slashes included, a text stands
; beside its neighbours with no slash, and `... ?rest` is the parts that are left.
(concept :page/path :the router.dialog/path :as any)

; The path a tab has open, as the router puts it on the tab: a list of what
; stands between the slashes, each variable's value in its place.
(concept :route/at :the router.dialog/at :as any)

; The path of the page open in a tab, the condition of a route.
(concept :route/path :the router.dialog/route :as any)
(rule (deduce (?tab :route/path ?path))
  (?tab :route/at ?path :in :session))
