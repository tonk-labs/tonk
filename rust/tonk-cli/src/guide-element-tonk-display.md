# Displaying a view

When you know the view on this branch, read it as a relation. Use the
host's `tonk-display` element when the model comes from data or the
display needs a branch context.

## Follow a reference on the same branch

```clj
(concept :book/author :the demo.book/author :as entity)
(concept :author/name :the demo.author/name :as text)
(concept :author/label :the demo.author.name.view/label :as {:html any})
(view/html (?author :author/label [:span ?name])
  (?author :author/name ?name))
(concept :book/byline :the demo.book.author.view/ui :as {:html any})
(view/html (?book :book/byline [:p "By " ?label])
  (?book :book/author ?author)
  (?author :author/label {:html ?label}))
```

The author entity joins the book and its label. Read `:html` to place
the label in the parent. To collect several labels use a spread as in
`tonk help views`.

## Display the model chosen by a route

```clj
(concept :site/concept :the xyz.tonk.site/concept :as entity)
(concept :site/drawn :the xyz.tonk.site/drawn :as text)
(concept :site/shown :the xyz.tonk.site.concept.view/ui :as {:html any})
(view/html (?site :site/shown [:tonk-display {:entity ?site :model ?model :relation ?drawn}])
  (?site :site/concept ?model :in :session)
  (?site :site/drawn ?drawn :in :session))
```

The site is the subject. The model names what to render on that subject.
The relation names the view to draw, which for a page is the page itself.
Leave it out to draw the model's own view.
The host must know the model and have an implementation of the element.

## Carry a branch context

```clj
(concept :site/repo :the xyz.tonk.site/repo :as text)
(concept :site/branch :the xyz.tonk.site/branch :as text)
(concept :site/replica :the xyz.tonk.site/replica :as entity)
(concept :site/replica-view :the xyz.tonk.site.replica.view/ui :as {:html any})
(view/html (?site :site/replica-view
            [:tonk-display {:with [?branch "@" ?repo] :entity ?replica :model :xyz.tonk/space}])
  (?site :site/repo ?repo :in :session)
  (?site :site/branch ?branch :in :session)
  (?site :site/replica ?replica :in :session))
```

The `:with` attribute combines branch and repository. Check the context
as well as the entity when a nested display appears blank.
