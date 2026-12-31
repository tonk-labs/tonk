# Routes

A route is a page and the path that opens it. The worker matches the path
beneath the space root, writes what it found on the tab's site in the
session, and draws the page for that tab.

## A notes index

```clj
(concept :page/path :the router.dialog/path :as any)
(concept :route/path :the router.dialog/route :as any)
(concept :note/title :the demo.note/title :as text)
(assert (note:first :note/title "First note"))
(assert (:notes/index :page/path* '[:notes]))
(view/html (?tab :notes/index ?view)
  (?tab :route/path [:notes])
  (?note :note/title ?title)
  (?view = [:main
             [:h1 "Notes"]
             [:ul ... (distinct [:li [:a {:href ["/notes/" ?note]} ?title]])]]))
```

A page is a view of the tab and a path that leads to it. The path is a list of
what stands between the slashes. `:page/path*` says it of the page's name, and
that is what the worker looks an address up in. `:route/path` says it of the
tab that is open there, a condition of the view like the others. Write the
same list in both. `?tab` is a variable, so its name is yours. The view reads
titles from memory and puts the note's identity in the link.

## A note page

```clj
(concept :page/path :the router.dialog/path :as any)
(concept :route/path :the router.dialog/route :as any)
(concept :note/title :the demo.note/title :as text)
(assert (:notes/page :page/path* '[:notes (entity ?note)]))
(view/html (?tab :notes/page ?view)
  (?tab :route/path [:notes (entity ?note)])
  (?note :note/title ?title)
  (?view = [:article
             [:h1 ?title]
             [:a {:href "/notes"} "All notes"]]))
```

Open `/space/<space>/notes/note:first` to test the host. `(entity ?note)`
takes an entity, slashes included, since its name may hold them. If the page is empty, check
the path, then the title on that exact note.

## The space and branch of a page

```clj
(concept :page/path :the router.dialog/path :as any)
(concept :route/path :the router.dialog/route :as any)
(concept :route/context :the xyz.tonk.page/context :as {:repository text :branch text})
(assert (:notes/board :page/path* '[:board]))
(view/html (?tab :notes/board ?view)
  (?tab :route/path [:board])
  (?tab :route/context {:repository ?repository :branch ?branch})
  (?view = [:tonk-display {:with [?branch "@" ?repository] :model :demo.notes/board}]))
```

Give both to a nested display when its children need the branch.

## One page at several paths

A page can have several paths. Where they show different things, write a page
for each, all naming the same element.

```clj
(concept :page/path :the router.dialog/path :as any)
(concept :route/path :the router.dialog/route :as any)
(assert (:hub/account :page/path* '[:account]))
(view/html (?tab :hub/account ?view)
  (?tab :route/path [:account])
  (?view = [:my-hub {:section "account"}]))
(assert (:hub/settings :page/path* '[:settings]))
(view/html (?tab :hub/settings ?view)
  (?tab :route/path [:settings])
  (?view = [:my-hub {:section "settings"}]))
```

Where the markup is large, write it once as a view of the tab, and have each
page read it:

```clj
(concept :page/path :the router.dialog/path :as any)
(concept :route/path :the router.dialog/route :as any)
(view/html (?tab :hub/view ?view)
  (?tab :route/path [?section])
  (?view = [:section [:h1 ?section] [:p "All that is here."]]))
(assert (:hub/account :page/path* '[:account]))
(view/html (?tab :hub/account ?view)
  (?tab :route/path [:account])
  (?tab :hub/view {:html ?hub})
  (?view = [:main ?hub]))
(assert (:hub/settings :page/path* '[:settings]))
(view/html (?tab :hub/settings ?view)
  (?tab :route/path [:settings])
  (?tab :hub/view {:html ?hub})
  (?view = [:main ?hub]))
```

The page places what it reads in an element of its own.

## What is stored

```clj
(concept :page/path :the router.dialog/path :as any)
(concept :site/concept :the xyz.tonk.site/concept :as entity)
(concept :route/at :the router.dialog/at :as any)
(select (?page :page/path* ?path))
(select (?site :site/concept ?page :in :session))
(select (?site :route/at ?path :in :session))
```

A path is a fact of its page's name. The star adds one beside those the page
has, and `retract` takes one back. The site has the page a tab opened and its path, with each variable's value in its place.

## Path and navigation reference

- A keyword is itself. `?day` takes one part, never a slash:
  `[:day ?day]` opens for `/day/1` and not for `/day/1/2`.
- A bare variable is one part, and a variable with a type takes a whole value
  of that type, slashes included for an entity or a text: `(entity ?note)`,
  `(text ?name)`. So `(text ?day)` opens for `/1/2` where `?day` does not.
- `... ?rest` takes the parts that are left as a list, none among them, as
  in any list: `[:files ... ?rest]` opens for `/files` and `/files/a/b`.
- `(option ?day)` at the end may be left out.
- A text stands beside its neighbours as it is written, with no slash:
  `[(entity ?item) "@" (text ?model)]` opens for
  `/note:first@app/note`. Each variable takes up to the first occurrence of
  the text after it, and the last one the rest: `/a:b@c@d` gives `a:b` and
  `c@d`.
- What a variable took is percent-decoded text, or an entity where it is
  written `(entity ?note)`.
- Fixed parts take precedence over `?day`, and that over what goes past
  slashes. More fixed text makes `[:notes (entity ?note)]` more specific
  than `[(text ?model)]`. Where two paths are the same, one the space wrote wins
  over the library's, and then the one stored later.
- The site is per tab. Navigation replaces the previous path.
- Keep in-space links rooted at the space. The host reserves `/join`,
  `/account` and `/inspector` for profile pages. Test navigation in the
  browser. Rendering a model by name does not test route selection.
