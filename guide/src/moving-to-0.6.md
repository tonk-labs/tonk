# Moving to 0.6

## Check the layer first

**A 0.5 read asked every layer. A 0.6 read that names none asks only
`:memory`.** A query can still pass the checker and return no rows.
Check every read you rewrite, including conditions in rules, views and
`unless`. Here a person’s name is present only in the session.

**0.5** asks across layers.

```yaml 0.5
xyz.tonk.person: { this: ?p, name: ?name }
```

**0.6** can ask three different questions. The assertion supplies a sample
session fact so you can see the difference on an empty branch.

```clj
(concept :person/name :the xyz.tonk.person/name :as text)
(assert (p:3 :person/name "Lee" :in :session))
(select (?p :person/name ?name))
(select (?p :person/name ?name :in _))
(select (?p :person/name ?name :in :session))
```

The first question misses that fact. The second preserves the old search.
The third asks only the session. If several layers have values for one
subject, `:in _` still elects one. Add `*` to the relation to read them all.
A command name ending in `!` reads the channel. Put the layer on the use,
never on the declaration. The distinction matters when rewriting source.
A rule carried by Dialog's rule upgrade keeps its original layer choice.

## What happens to a stored space

The [stored-space converter](https://github.com/dialog-db/dialog-db/issues/2391)
works from the space itself. You need the original files only if you want to
edit their source. The following is the status reported there.

- **Implemented in the converter.** Tonk reads definitions from name,
  field and type facts. It converts a command and its rules together.
  For a view it reads the saved HTML, model and events. Source comments
  outside the template and the original file name cannot be recovered.
  A notebook query becomes a `clojure` cell. A cell that writes stays
  aside because the old notebook never executed it.
- **Check the outcome.** A definition that cannot be read or converted
  stays as data with a reason. It does not run. For a missing model, supply
  the model the view should show. For an entity taken from an event, bind
  it in the row. Scripts and inline JavaScript handlers cannot run in a
  view. Check the notes for omitted styles and fonts. Directory order can
  change. A query for definitions can lose built-ins, and a converted
  notebook query may show a record instead of all the old columns.
- **Planned, not confirmed end to end.** The target is one migration
  before the first commit, no further writes on a second run, and one
  copy of each definition when independently upgraded devices sync.
  The issue does not yet establish the update prompt, where to open the
  owner's report, or what a device left on 0.5 will see. Do not assume
  that an older device can read an upgraded space.

## Rewrite a source file

Keep the original for comparison. Put the new forms in a `.clj` file.
In a 0.6 build use `tonk eval pets.clj` in a practice space. A semicolon
starts a comment. A variable starts with `?`. Each `_` ignores a value.
An entity is an unquoted address such as `p:1`. Text takes double quotes.

A concept has a short name for use in the document and a full name after
`:the`. Preserve the stored attribute's domain and name exactly. Changing
the domain silently points reads at different facts. When the concept is
itself a value, use the full name with a leading colon, as in the route below.

Each 0.6 block is a complete document for the checker. The old blocks are
input for the 0.5 tool only. Run related old blocks in the order shown.
Use separate commits for a command and the data it should act on.

## A concept, an assertion and three queries

In 0.5 a concept grouped fields. Here the name is required and the age
may be absent.

```yaml 0.5
concept!: &person
  description: Someone
  with:
    name: { description: Their name, the: xyz.tonk.person/name, as: text }
  maybe:
    age: { description: Their age, the: xyz.tonk.person/age, as: natural }
```

```yaml 0.5
person!:
  this: p:1
  name: "Ann"
  age: 41

person!:
  this: p:2
  name: "Zoe"
```

```yaml 0.5
person:
person: { this: p:1 }
person: { name: "Ann" }
```

In 0.6 declare each field, then declare the record and derive it from the
fields. Store the fields. The record follows from the rule.

```clj
(concept :person/name :the xyz.tonk.person/name :as text)
(concept :person/age :the xyz.tonk.person/age :as natural)
(concept :tonk/person :the xyz.tonk/person :as {:name text :age (option natural)})
(rule (deduce (?this :tonk/person {:name ?name :age (option ?age)}))
  (?this :person/name ?name :in _)
  (?this :person/age (option ?age) :in _))
(assert (p:1 :person/name "Ann" :person/age 41))
(assert (p:2 :person/name "Zoe"))
(select (?p :tonk/person ?person :in _))
(select (p:1 :tonk/person ?person :in _))
(select (?p :tonk/person ?person :in _)
  (?p :person/name "Ann" :in _))
```

The first read finds both people. The other two find Ann with her age.
Asking only for the name would lose the age column. Use `option` in the
record type, the rule head and the condition so Zoe remains an answer.

- For an old `attribute!` declaration, define the field once. Reuse it when
  the concept repeats the same attribute inline or refers to its anchor.
  A field outside the concept's `with` and `maybe` sections stays separate.
- Keep `text`, `entity`, `bytes` and `boolean`. A description can become a
  comment. A list of examples in a description does not restrict an entity
  to those values.
- An old concept pinned with `this` has no separate pin in the new
  declaration. Choose a full name for the record in your domain. Give
  different records different names even when their fields coincide.
  Keep the actual subjects of stored facts. If the old tool assigned
  them from content, look up those addresses before writing references.

## Several values and a dictionary

```yaml 0.5
concept!: &note
  with:
    tag: { description: Its tags, the: xyz.tonk.note/tag, as: text, pick: :all }

concept!: &widget
  with:
    part:
      description: Its parts
      the: "xyz.tonk.widget.part"
      as: {[symbol]: text}

---

note!:
  this: n:1
  tag: "red"

note!:
  this: n:1
  tag: "blue"

widget!:
  this: w:1
  part: { head: "round", tail: "long" }
```

```clj
(concept :note/tag :the xyz.tonk.note/tag :as text)
(concept :widget/part :the xyz.tonk.widget.part :as {text text})
(assert (n:1 :note/tag* "red"))
(assert (n:1 :note/tag* "blue"))
(assert (w:1 :widget/part {"head" "round"}))
(assert (w:1 :widget/part {"tail" "long"}))
(select (?n :note/tag* ?tag :in _))
(select (?w :widget/part {?key ?value} :in _))
```

For `pick: :all` put the star on every use that needs all values, including
writes in rules. A plain write replaces the previous values. A plain read
elects one. The tags give two rows. The old widget gave one dictionary.
The new query gives a row per entry. Read the key and value together.
A dictionary names a domain after `:the`, without a slash. The example
uses text keys. A position-keyed list of entities uses `{position entity}`.

## A command and its effect

```yaml 0.5
attribute!: &count
  description: The counter's current value
  the: xyz.tonk.counter/count
  as:  natural

concept!: &counter
  with:
    count: count

command!: &increment
  with:
    subject:
      description: The counter to increment
      the: xyz.tonk.counter.increment/subject
      as:  entity

rule!:
  assert!: counter
  when:
    - assert: increment
      where: { subject: ?this }
    - assert: counter
      where: { this: ?this, count: ?old }
    - assert: math/sum
      where: { of: ?old, with: 1, is: ?count }
```

```yaml 0.5
counter!: { this: c:1, count: 4 }
```

```yaml 0.5
increment!: { subject: c:1 }
```

```clj
(concept :counter/count :the xyz.tonk.counter/count :as natural)
(concept :counter/increment :the xyz.tonk.counter/increment :as {:subject entity})
(induce {:when #{(_ :counter/increment! {:subject ?this})
                 (?this :counter/count ?old :in _)
                 ({:of ?old :with 1} math-sum ?count)}
         :assert #{(?this :counter/count ?count)}})
(assert (c:1 :counter/count 4))
```

Run the next block after committing the preceding one. The declaration is
repeated for the standalone checker. The installed rule supplies the effect.

```clj
(concept :counter/increment :the xyz.tonk.counter/increment :as {:subject entity})
(:counter/increment! {:subject c:1})
```

```clj
(concept :counter/count :the xyz.tonk.counter/count :as natural)
(select (c:1 :counter/count ?count :in _))
```

Expect five. A command now sends one record. Two commands with the same
fields have different names. Use the command subject instead of `_` if
the old rule used the invocation as a new entity. Identical invocations
can have the same subject.

For an old rule that concluded a fact, use `deduce` as in the person
example. For an effect use `:assert` or `:retract` with the exact facts
to change. A rule without a command can fire as its inputs change and
restore something a person edited. For a user action, require a command.
For automatic work, end the condition, for instance by retracting an
inbox item. A rule that keeps incrementing what it reads cannot finish.

## A view and its event

```yaml 0.5
attribute!: &todo/title
  description: What to do
  the: xyz.tonk.todo/title
  as: text

concept!: &todo
  with:
    title: todo/title
  maybe:
    done: { description: Whether it is, the: xyz.tonk.todo/done, as: boolean }

event!: &on/rename
  type: "submit"
  prevent-default: true
  where:
    todo: "{this}"
    title: ".currentTarget.elements.title.value"

command!: &todo/rename
  with:
    todo: { description: Which, the: xyz.tonk.todo.rename/todo, as: entity }
    title: { description: To what, the: xyz.tonk.todo.rename/title, as: text }

view!:
  this: todo
  show:
    ui: |
      <li><input type="checkbox" checked={done}><form on:rename=todo/rename><input name="title" value={title}></form></li>
    directory: |
      <section><h2>Tasks</h2><tonk-display model=todo view=ui></tonk-display></section>
```

```clj
; What to do
(concept :todo/title :the xyz.tonk.todo/title :as text)
; Whether it is
(concept :todo/done :the xyz.tonk.todo/done :as boolean)

(concept :todo/rename :the xyz.tonk.todo/rename :as {:todo entity :title text})

(concept :todo-view/ui :the xyz.tonk.todo.view/ui :as {:html any})
(view/html (?this :todo-view/ui
             [:li
               [:input {:type "checkbox" :checked (option ?done)}]
               [:form {:onsubmit {:assert (:todo/rename! {:todo ?this :title .currentTarget.elements.title.value})
                                  :prevent-default true}}
                 [:input {:name "title" :value ?title}]]])
  (?this :todo/title ?title :in _)
  (?this :todo/done (option ?done) :in _))

(concept :site/repo :the xyz.tonk.site/repo :as text)
(concept :todo-view/directory :the xyz.tonk.todo.view/directory :as {:html any})
(view/html (?site :todo-view/directory [:section [:h2 "Tasks"] ... (distinct ?row)])
  (?site :site/repo _ :in :session)
  (?todo :todo-view/ui {:html ?row}))
```

The submit handler takes the entity from the row and the title from the
named input. Put `:prevent-default` or `:stop-propagation` beside `:assert`.
For a plain click, `:onclick` takes the command directly. An event supplies
text, numbers or booleans. It cannot supply an entity. Bind that in the
view's conditions.

Give each facet a relation. The library turns `xyz.tonk/todo` into
`xyz.tonk.todo.view/ui` and `xyz.tonk.todo.view/directory`. Keep the
subject when nesting another view. Read its `:html` member as the directory
does. A spread of `distinct` rows collapses identical markup and orders by
the result. A handler carrying the subject can distinguish similar rows.
The session condition gives the directory a subject even with no tasks.
