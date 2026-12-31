# Routes

A route associates a path beneath the space root with a page model. The
worker matches the path and writes the result on the tab's site in the
session. Keep the route on the branch. Read the site in `:session`.

## A notes index

```clj
(concept :route/path :the xyz.tonk.route/path :as text)
(concept :route/concept :the xyz.tonk.route/concept :as entity)
(concept :site/repo :the xyz.tonk.site/repo :as text)
(concept :site/branch :the xyz.tonk.site/branch :as text)
(concept :notes/index :the demo.notes/index :as {:repo text :branch text})
(rule (deduce (?site :notes/index {:repo ?repo :branch ?branch}))
  (?site :site/repo ?repo :in :session)
  (?site :site/branch ?branch :in :session))
(assert (id:route/notes :route/path "/notes" :route/concept :demo.notes/index))
(concept :note/title :the demo.note/title :as text)
(assert (id:notes/first :note/title "First note"))
(concept :index-view/ui :the demo.notes.index.view/ui :as {:html any})
(view/html (?site :index-view/ui
            [:main [:h1 "Notes"] [:ul ... (distinct [:li [:a {:href ["/notes/" ?note]} ?title]])]])
  (?site :notes/index {:repo ?repo :branch ?branch})
  (?note :note/title ?title))
```

The route stores the full model name as an entity. The rule identifies a
site by its repository and branch. The view reads titles from memory and
puts the note's identity in the link. The route and view are separate
definitions. The page finds the view by its attribute,
`demo.notes.index.view/ui` for the model `demo.notes/index`. `tonk help
views` says how that name is made.

## A note page

```clj
(concept :route/path :the xyz.tonk.route/path :as text)
(concept :route/concept :the xyz.tonk.route/concept :as entity)
(concept :site/entity :the xyz.tonk.site/entity :as entity)
(concept :notes/detail :the demo.notes/detail :as {:note entity})
(rule (deduce (?site :notes/detail {:note ?note}))
  (?site :site/entity ?note :in :session))
(assert (id:route/note :route/path "/notes/{*entity}" :route/concept :demo.notes/detail))
(concept :note/title :the demo.note/title :as text)
(concept :detail-view/ui :the demo.notes.detail.view/ui :as {:html any})
(view/html (?site :detail-view/ui [:article [:h1 ?title] [:a {:href "/notes"} "All notes"]])
  (?site :notes/detail {:note ?note})
  (?note :note/title ?title))
(select (?site :detail-view/ui ?page))
```

Open `/space/<space>/notes/id:notes/first` to test the host. The capture
spans the slash in the identifier. A site without the captured entity
cannot satisfy the detail rule. If the page is empty, check the route,
then the site facts, then the title on that exact note.

```clj
(concept :route/path :the xyz.tonk.route/path :as text)
(concept :route/concept :the xyz.tonk.route/concept :as entity)
(concept :site/concept :the xyz.tonk.site/concept :as entity)
(concept :site/entity :the xyz.tonk.site/entity :as entity)
(select (?route :route/path ?path :route/concept ?model))
(select (?site :site/concept ?model :in :session))
(select (?site :site/entity ?entity :in :session))
```

## Pattern and navigation reference

- Use the same route entity to change its path or model in place.
- A literal matches itself. `{name}` captures one segment. `{*name}`
  can cross slashes. Captures are percent-decoded. Use `entity` for an
  entity URI. The other path parameters are text.
- Static paths take precedence over single-segment parameters, then
  catch-alls. More literal text makes `/notes/{*entity}` more specific
  than `/{*model}`. Avoid duplicate routes. Prefer a new path to replacing
  a library page.
- The site is per tab. Navigation replaces the previous captures. The
  worker also supplies the repository and branch. Pass both to a nested
  display when its children need the branch context.
- Keep in-space links rooted at the space. The host reserves `/join`,
  `/account` and `/inspector` for profile pages. Test navigation in the
  browser. Rendering a model by name does not test route selection.
