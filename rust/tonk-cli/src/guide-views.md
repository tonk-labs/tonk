# Views

A view is a rule with markup as its result. It can read stored facts, a
derived record or the result of another view. Use `tonk help notation` for
the data model and `tonk help events` to make controls change facts.

## One row

```clj
(concept :task/title :the demo.task/title :as text)
(concept :task/line :the demo.task.title.view/ui :as {:html any})
(view/html (?item :task/line [:li {:class "task"} ?title])
  (?item :task/title ?title))
(select (?item :task/line ?line))
```

The first entry in the tuple names an element. Put attributes in a record
after the name, then supply the children in order. Here `?title` is a text
child. The answer wraps the markup in `:html`.

## How a page finds a view

A page looks for a view by its attribute. For the concept `demo.task/title`
that is `demo.task.title.view/ui`: the concept's domain and name joined by a
dot, then `.view/` and the view's name. The `concept` line above gives the
view that attribute, and the short name `:task/line` can be any you like.
Without that line the view is saved and answers a `select`, but no page
draws it.

- `ui` is drawn for one entity: `/task:one@task/title`, a result in a
  notebook, a `tonk-display` with an `:entity`.
- `directory` is drawn for the concept as a whole: `/task/title`. Without one,
  the page draws the `ui` of each entity.
- Any other name is drawn where it is asked for: `/task:one@task/title!label`,
  or `:view "label"` on a `tonk-display`.

A page that finds no view shows the facts and the `concept` line to write.

## Rows and a directory

<!-- tested-example: task-views -->
```clj
(concept :task/title :the integration.task/title :as text)
(concept :task/done :the integration.task/done :as boolean)
(concept :task/toggle :the integration.task/toggle :as {:item entity})
(rule (_ :task/toggle! {:item ?item})
  (?item :task/done ?done)
  (?done boolean-not ?next)
  (assert (?item :task/done ?next)))
(concept :task/row :the integration.task.title.view/ui :as {:html any})
(view/html (?item :task/row
            [:li [:input {:type "checkbox" :checked ?done
                          :onchange (:task/toggle! {:item ?item})}]
             ?title])
  (?item :task/title ?title :task/done ?done))
(concept :task/directory :the integration.task.title.view/directory :as {:html any})
(view/html (app:tasks :task/directory [:main [:h1 "Tasks"] [:ul ... (distinct ?row)]])
  (?item :task/row {:html ?row}))
(select (app:tasks :task/directory ?directory))
```

The row belongs to an item. The directory has a fixed subject. The
`...` puts the collected rows inside the list. `distinct` compares the
resulting values. Two plain lines with identical titles collapse into
one. Here the handler includes the item, so two different tasks with the
same title still get separate checkboxes. To order rows by a key, place
the key and row in a map after the spread.

## Order and optional values

```clj
(concept :task/title :the demo.task/title :as text)
(concept :task/due :the demo.task/due :as text)
(concept :task/by-title :the demo.task.title.view/by-title :as {:html any})
(view/html (app:tasks :task/by-title
            [:ul ... (list [:li ?title (option [:small ?due])] :by ?title)])
  (?item :task/title ?title :task/due (option ?due)))
```

The option in the condition keeps tasks without a due date. The option
in the markup omits the whole small element if the date is missing.
Use a key that distinguishes the rows you need to keep.

## Follow a reference

```clj
(concept :comment/author :the demo.comment/author :as entity)
(concept :person/name :the demo.person/name :as text)
(concept :person/label :the demo.person.name.view/label :as {:html any})
(view/html (?person :person/label [:span ?name])
  (?person :person/name ?name))
(concept :comment/byline :the demo.comment.author.view/ui :as {:html any})
(view/html (?comment :comment/byline [:p "By " ?label])
  (?comment :comment/author ?author)
  (?author :person/label {:html ?label}))
```

Read the label on the referenced person. If the comment has no author,
or the author has no matching label, this byline has no answer. Use
separate relations for a label, title, full row and directory. For a model
chosen at runtime or a display on another branch, see `tonk help tonk-display`.

## A space home

Inspect the existing home first. The library seeds the name `id:tonk/space`
and the replica subject comes from the session.

```clj
(select (:memory claim-one {:the :db.name/referent :of id:tonk/space :is ?home}))
```

This example derives a home page from the replica and lists titles.
It defines and queries the view. It leaves the host's home selection alone.
This recipe has not yet been run against the worker.

<!-- tested-example: space-home -->
```clj
(concept :replica/subject :the dialog.replica/subject :as entity)
(concept :task/title :the integration.task/title :as text)
(concept :home/page :the demo.home/page :as {:subject entity})
(rule (deduce (?replica :home/page {:subject ?subject}))
  (?replica :replica/subject ?subject :in :session))
(concept :home-view/ui :the demo.home.page.view/ui :as {:html any})
(view/html (?replica :home-view/ui [:main [:h1 "Tasks"] [:ul ... (distinct [:li ?title])]])
  (?replica :home/page {:subject ?subject})
  (?task :task/title ?title))
(select (?replica :home-view/ui ?page))
```

Only replace the home with explicit authorization. Confirm how the host
associates a page model with its view before changing the name. Read it
back and open the space root to verify the result.

## Styling and custom elements

Use classes for styles supplied by the app. The HTML policy checks element
and attribute names when you define a view. Keep scripts and stylesheets
in the host. A hyphenated tag needs an implementation on the page. Checking
its markup cannot tell you whether the element actually loaded.

An installed element can have methods, getters and setters. For example,
the library stores methods in a dictionary from method name to source.
The question returns one row per method, with its name and source.

```clj
(concept :element/method :the xyz.tonk.element.method :as {text text})
(select (?element :element/method {?name ?source}))
```

Use `tonk help tonk-code`, `tonk help tonk-prose` and `tonk help tonk-table`
for editor data and events. Pass the row identity into commands. Receive
edited values through the event paths the host permits.

## Portal content

The portal view passes an entire document to the host's portal element.

```clj
(concept :portal/content :the xyz.tonk.portal/content :as text)
(concept :portal-view/ui :the xyz.tonk.portal.view/ui :as {:html any})
(view/html (?page :portal-view/ui [:tonk-portal {:content ?content}])
  (?page :portal/content ?content))
```

Treat document content as untrusted. Inspecting the outer markup only
verifies the value passed to the element. Open the page to check rendering,
navigation and interaction.
