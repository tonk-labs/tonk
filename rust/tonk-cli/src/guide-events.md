# Events and effects

Start with one click. What should it mean, which item should it change, and
what should you see on the next read? The command names the action. The rule
specifies its effect. The view supplies the item when someone clicks.

## Increment a counter

```clj
(concept :counter/count :the demo.counter/count :as integer)
(concept :counter/increment :the demo.counter/increment :as {:subject entity})
(rule (_ :counter/increment! {:subject ?this})
  (?this :counter/count ?old)
  ({:of ?old :with 1} math-sum ?next)
  (assert (?this :counter/count ?next)))
(concept :counter/button :the demo.counter.count.view/ui :as {:html any})
(view/html (?this :counter/button
            [:button {:onclick (:counter/increment! {:subject ?this})} ?count])
  (?this :counter/count ?count))
(assert (counter:desk :counter/count 0))
(select (counter:desk :counter/button ?button))
```

The handler is a command value. Reading the button never increments the
count. Test the write separately in a practice space with an initialized
counter. The same rule also handles the button click.

```clj
(concept :counter/count :the demo.counter/count :as integer)
(concept :counter/increment :the demo.counter/increment :as {:subject entity})
(rule (_ :counter/increment! {:subject ?this})
  (?this :counter/count ?old)
  ({:of ?old :with 1} math-sum ?next)
  (assert (?this :counter/count ?next)))
(:counter/increment! {:subject counter:desk})
```

Query the count in a new request. Don't replay a click to verify it.

```clj
(concept :counter/count :the demo.counter/count :as integer)
(select (counter:desk :counter/count ?count))
```

## Toggle a flag

```clj
(concept :task/title :the demo.task/title :as text)
(concept :task/done :the demo.task/done :as boolean)
(concept :task/toggle :the demo.task/toggle :as {:item entity})
(rule (_ :task/toggle! {:item ?item})
  (?item :task/done ?done)
  (?done boolean-not ?next)
  (assert (?item :task/done ?next)))
(concept :task/row :the demo.task.title.view/ui :as {:html any})
(view/html (?item :task/row
            [:li [:input {:type "checkbox" :checked ?done
                          :onchange (:task/toggle! {:item ?item})}]
             ?title])
  (?item :task/title ?title :task/done ?done))
```

Use a native checkbox. Its `:checked` comes from the stored boolean. Its
`:onchange` sends the row entity. The rule reads the flag and flips it.
A checkbox moves under your pointer even if no write succeeds. Read the
flag back and reload the page to test persistence.

## Remove a row from a list

```clj
(concept :task/title :the demo.task/title :as text)
(concept :list/item :the demo.list/item :as entity)
(concept :list/name :the demo.list/name :as text)
(concept :list/remove :the demo.list/remove :as {:list entity :item entity})
(rule (_ :list/remove! {:list ?list :item ?item})
  (retract (?list :list/item* ?item)))
(concept :list/contents :the demo.list.name.view/ui :as {:html any})
(view/html (?list :list/contents
            [:ul ... (distinct [:li ?title
                               [:button {:onclick (:list/remove! {:list ?list :item ?item})}
                                "Remove"]])])
  (?list :list/name _)
  (?list :list/item* ?item)
  (?item :task/title ?title))
```

The button carries both the list and the item, so removing a task from this
list preserves its title and its membership in other lists. A handler can
use any value bound by the view's conditions.

## Submit a form and create a task

```clj
(concept :task/title :the demo.task/title :as text)
(concept :task/done :the demo.task/done :as boolean)
(concept :list/name :the demo.list/name :as text)
(concept :list/item :the demo.list/item :as entity)
(concept :task/add :the demo.task/add :as {:list entity :title text})
(rule (?item :task/add! {:list ?list :title ?title})
  (assert (?item :task/title ?title :task/done false))
  (assert (?list :list/item* ?item)))
(concept :list/form :the demo.list.name.view/form :as {:html any})
(view/html (?list :list/form
            [:form {:onsubmit {:assert (:task/add! {:list ?list
                                                    :title .currentTarget.elements.title.value})
                               :prevent-default true}}
             [:label ?name [:input {:name "title"}]]
             [:button {:type "submit"} "Add"]])
  (?list :list/name ?name))
```

The list is known when drawing the form. The title arrives later, when
the form submits. The input's `:name` must match the name between `elements`
and `value`. Use `:prevent-default true` to keep the browser on the page.

The rule takes the command's own subject as the task entity. Dialog derives
it from the command relation and value. Repeating the same list and title
can therefore identify the same task. Do not depend on a new identifier
for each identical submission.

## Receive an editor change

```clj
(concept :prose/content :the io.gozala.prose/content :as text)
(concept :prose/edit :the xyz.tonk.prose/edit :as {:subject entity :content text})
(rule (_ :prose/edit! {:subject ?doc :content ?content})
  (assert (?doc :prose/content ?content)))
(concept :prose/editor :the io.gozala.prose.content.view/editor :as {:html any})
(view/html (?doc :prose/editor
            [:prose-editor {:onchange (:prose/edit! {:subject ?doc :content .detail.content})}
             ?content])
  (?doc :prose/content ?content))
```

The editor supplies the versioned content on the event. Keep the document
identity from the view. The handler states how to fill the command record
directly. The host must supply the custom element and the event it advertises.

## Check the handler

The checker refuses a handler that omits a required member. Here `:thing`
replaces `:item`. Use the item bound by the row as in the checkbox example.

```clj error="it leaves out :item and gives :thing"
(concept :task/toggle :the demo.task/toggle :as {:item entity})
(view/html (app:tasks :task/broken [:button {:onclick (:task/toggle! {:thing task:one})} "Toggle"]))
```

Event paths are restricted. Use a path the host supplies, such as
`.target.value` for an input. A handler cannot read arbitrary browser state.

An event cannot supply an entity. This example is refused because
`.detail.item` could carry text, a number or a boolean. Take the entity
from the view's conditions, as in the working checkbox above.

```clj error="text, a number or a boolean"
(concept :task/toggle :the demo.task/toggle :as {:item entity})
(view/html (app:tasks :task/bad-source
            [:button {:onclick (:task/toggle! {:item .detail.item})} "Toggle"]))
```

## When the click appears to do nothing

1. Ask for the row. A required condition without a match leaves the row out.
2. Inspect the handler in the result. Check the command name, member types,
   target entity and event name. A button in a form may submit it.
3. Inspect the rule's other conditions on that entity and in the right layer.
4. Check the write result and read the stored value again. Then check the
   view and the live page separately. An HTML snapshot cannot test dispatch.
