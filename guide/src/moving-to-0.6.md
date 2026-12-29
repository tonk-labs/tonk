# Moving to 0.6

## Check the layer first

**A 0.5 read asked every layer. A 0.6 read that names none asks only
`:memory`.** A query can still pass the checker and return no rows.
Check every read you rewrite, including conditions in rules, views and
`unless`. Try this on a practice branch with Ann and Zoe in memory and Lee
in the session.

**0.5** asks across layers.

```yaml 0.5
xyz.tonk.person: { this: ?p, name: ?name }
```

**0.6** can ask three different questions. These assertions supply
the sample facts on an empty branch.

```clj
(concept :person/name :the xyz.tonk.person/name :as text)
(assert (p:1 :person/name "Ann"))
(assert (p:2 :person/name "Zoe"))
(assert (p:3 :person/name "Lee" :in :session))
(select (?p :person/name ?name))
(select (?p :person/name ?name :in _))
(select (?p :person/name ?name :in :session))
```

The first finds Ann and Zoe. The second preserves the old search and
finds all three. The third finds only Lee. If several layers have values for one
subject, `:in _` still elects one. Add `*` to the relation to read them all.
For an old field marked `in: "session:"` put `:in :session` on its reads.
The old control layer becomes `:channel`. A command name ending in `!`
reads that channel. Put the layer on the use, never on the declaration.
A read of a derived record cannot change which layers its rule searched. The distinction matters when rewriting source.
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
Use separate commits for a command and the data it should act on. Start
the next example on a fresh branch so Lee is no longer in the session.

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

Run each old question separately. In one document the old questions can
constrain each other.

```yaml 0.5
person:
```

```yaml 0.5
person: { this: p:1 }
```

```yaml 0.5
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

## Choose what a read returns

A 0.5 `pick` belonged to an attribute. In 0.6 look at each use. A plain
read asks for the elected value. For all values use a star. For the least
or greatest value, move `pick: :min` or `pick: :max` to `min` or `max`
around the variable on a starred read. These compare values, not the times they were written.

```clj
(concept :note/tag :the xyz.tonk.note/tag :as text)
(assert (n:1 :note/tag* "red"))
(assert (n:1 :note/tag* "blue"))
(select (n:1 :note/tag* (max ?tag) :in _))
(select (n:1 :note/tag* (min ?tag) :in _))
```

### A listed value has no rank

In 0.5 a listed type could supply a preference order for `top`. A 0.6
listing says which cases are allowed. Reordering it makes no difference.
This attempt to take the greatest listed case is refused.

```clj error="a listing gives its cases no order"
(concept :task/level :the demo.task/level :as [:low :mid :high])
(select (?task :task/level* (max ?level)))
```

Give the cases numeric ranks. Keep each rank and case together so that
the winning row supplies both. Here high wins even though low came last.

```clj
(concept :task/level :the demo.task/level :as [:low :mid :high])
(concept :task/candidate :the demo.task/candidate :as {:rank natural :level entity})
(concept :task/winner :the demo.task/winner :as {:rank natural :level entity})
(rule (deduce (?t :task/candidate* {:rank 1 :level :low})) (?t :task/level* :low :in _))
(rule (deduce (?t :task/candidate* {:rank 2 :level :mid})) (?t :task/level* :mid :in _))
(rule (deduce (?t :task/candidate* {:rank 3 :level :high})) (?t :task/level* :high :in _))
(rule (deduce (?t :task/winner {:rank (max ?r) :level ?level}))
  (?t :task/candidate* {:rank ?r :level ?level}))
(assert (task:one :task/level* :high))
(assert (task:one :task/level* :low))
(select (task:one :task/winner ?winner))
```

### First relation with a value

For an old field with `the: [xyz.x/a, xyz.x/b, xyz.x/c]`, read the first
one that exists. Each later rule excludes every earlier match. Check
absence across the same layers you searched for a value.

```clj
(concept :x/a :the xyz.x/a :as text)
(concept :x/b :the xyz.x/b :as text)
(concept :x/c :the xyz.x/c :as text)
(concept :x/to :the xyz.x/to :as text)
(rule (deduce (?x :x/to ?v)) (?x :x/a ?v :in _))
(rule (deduce (?x :x/to ?v)) (?x :x/b ?v :in _)
  (unless (?x :x/a _ :in _)))
(rule (deduce (?x :x/to ?v)) (?x :x/c ?v :in _)
  (unless (?x :x/a _ :in _))
  (unless (?x :x/b _ :in _)))
(assert (item:1 :x/c "third"))
(assert (item:1 :x/b "second" :in :session))
(select (item:1 :x/to ?chosen))
```

The answer is “second”. Looking only in memory for the missing earlier
values would also let the third rule through.

### One maximum across a dictionary or one under each key

For a dictionary with a maximum pick, 0.5.0 returned one maximum across all
entries. Its documentation described a maximum per key. Decide which
answer you need. The first rule below gives the observed result. The
other two mark each value beaten by another at its key, then keep only
unbeaten entries.

```clj
(concept :k/entry :the xyz.k :as {text text})
(concept :x/greatest :the xyz.x/greatest :as text)
(concept :x/each :the xyz.each :as {text text})
(concept :x/beaten :the xyz.x/beaten :as {:key text :value text})
(rule (deduce (?x :x/greatest (max ?v))) (?x :k/entry* {_ ?v} :in _))
(rule (deduce (?x :x/beaten* {:key ?k :value ?v}))
  (?x :k/entry* {?k ?v} :in _) (?x :k/entry* {?k ?w} :in _) (?w > ?v))
(rule (deduce (?x :x/each* {?k ?v}))
  (?x :k/entry* {?k ?v} :in _)
  (?beaten = {:key ?k :value ?v})
  (unless (?x :x/beaten* ?beaten)))
(assert (w:1 :k/entry* {"a" "blue"}))
(assert (w:1 :k/entry* {"a" "red"}))
(assert (w:1 :k/entry* {"b" "green"}))
(select (w:1 :x/greatest ?value))
(select (w:1 :x/each* {?key ?value}))
```

Expect red overall, red for a and green for b. Use text keys here.
[The keyword-key case](https://github.com/dialog-db/dialog-db/issues/2460)
has a separate limitation when the rule copies a key into a record.

### Rules to inspect by hand

The [rule migration notes](https://github.com/dialog-db/dialog-db/issues/2392)
describe a limit of Dialog's rule upgrade. It leaves a rule with the
alternative reads or collection picks above unchanged and reports the
reason under `dialog.rule/error`. Inspect the intended result before
rewriting it. That diagnostic is separate from Tonk's planned report.

Also check a relation fed by rules of two types where one depends on
itself through another relation. For example, integers flow from A to B
and back, while a separate rule adds text to A. In 0.5 a typed read could
be wrong even when an untyped read found everything. If the rule upgrade
sets one rule aside, the untyped read can now miss rows. Give integers
and text separate relations and check each result independently.
See [the recursive case](https://github.com/dialog-db/dialog-db/issues/1200).

## Numbers and formulas

The number four has one value. A read for `4.0` also finds `4`. The
declared type controls how a number is read. Keep a width when it matters.
For example, an old `natural:64` becomes `natural64`. Use `float` for a
64-bit float. Use `any` to read without a numeric conversion. That type also permits
non-numeric values.

```clj
(concept :box/count :the demo.box/count :as natural64)
(concept :box/weight :the demo.box/weight :as float)
(concept :box/value :the demo.box/value :as any)
(assert (box:one :box/count 4 :box/weight 1.5 :box/value 4))
(select (?box :box/value 4.0))
```

A formula takes its input on the left and gives its result on the right.
The old `is` field becomes that result. A single input needs no record.
Keep the input member names and replace the slash in the formula name
with a hyphen. For example, `math/difference` takes `of` and `subtract`.
The old `text/upper-case` took `of`. Its single input now goes directly
on the left. The old `text/concatenate` still needs both inputs.

```clj
(concept :sample/n :the demo.sample/n :as integer)
(concept :sample/name :the demo.sample/name :as text)
(concept :sample/report :the demo.sample/report
  :as {:sum integer :diff integer :product integer :remainder integer :label text})
(rule (deduce (?x :sample/report {:sum ?s :diff ?d :product ?p :remainder ?m :label ?label}))
  (?x :sample/n ?n :in _)
  (?x :sample/name ?name :in _)
  ({:of ?n :with 2} math-sum ?s)
  ({:of ?n :subtract 2} math-difference ?d)
  ({:of ?n :times 2} math-product ?p)
  ({:of ?n :by 2} math-modulo ?m)
  (?name text-upper-case ?upper)
  ({:first ?upper :second "!"} text-concatenate ?label))
(assert (sample:one :sample/n 5 :sample/name "Ann"))
(select (sample:one :sample/report ?report))
```

For division, use `math-quotient` with `:of` and `:by`. Text matching
takes `:text` and `:pattern`. The result is matching text.

```clj
(concept :sample/name :the demo.sample/name :as text)
(concept :sample/weight :the demo.sample/weight :as float)
(concept :sample/half :the demo.sample/half :as float)
(rule (deduce (?x :sample/half ?half))
  (?x :sample/name ?name :in _)
  (?x :sample/weight ?weight :in _)
  ({:text ?name :pattern "A*"} text-like ?matched)
  ({:of ?weight :by 2.0} math-quotient ?half))
(assert (sample:one :sample/name "Ann" :sample/weight 5.0))
(select (sample:one :sample/half ?half))
```

## Try a whole library file

[The old issue library](https://github.com/tonk-labs/tonk/blob/3ea7a04/rust/tonk-core/assets/library/issue.yaml)
declares six attributes. Only five occur in `with`. Keep the sixth,
`blocks`, separate. Otherwise a work item without a dependency would
disappear from the result. The comments suggest categories, but the
fields actually accept entities. Keep the final dot in addresses like
`bug:.`. Replacing it with a keyword changes the identity.

```clj
(concept :issue/title :the io.gozala.issue/title :as text)
(concept :issue/description :the io.gozala.issue/description :as text)
(concept :issue/type :the io.gozala.issue/type :as entity)
(concept :issue/priority :the io.gozala.issue/priority :as entity)
(concept :issue/status :the io.gozala.issue/status :as entity)
(concept :issue/blocks :the io.gozala.issue/blocks :as entity)
(concept :tracker/issue :the io.gozala/issue
  :as {:title text :description text :type entity :priority entity :status entity})
(rule (deduce (?i :tracker/issue {:title ?title :description ?description
                                 :type ?type :priority ?priority :status ?status}))
  (?i :issue/title ?title :in _)
  (?i :issue/description ?description :in _)
  (?i :issue/type ?type :in _)
  (?i :issue/priority ?priority :in _)
  (?i :issue/status ?status :in _))
(assert (issue:1 :issue/title "Crash" :issue/description "Open a file"
         :issue/type bug:. :issue/priority high:. :issue/status open:.))
(select (?i :tracker/issue ?record))
(assert (issue:1 :issue/blocks* issue:2))
(assert (issue:1 :issue/blocks* issue:3))
(select (issue:1 :issue/blocks* ?blocked))
```

When several fields need `:in _`, write a condition for each field. A
trailing layer on a pattern with several relations is refused.

For your own file, compare subjects first, then the required fields, then
the rows missing an optional field. Count the distinct targets of every
many-valued relation separately.

## Derive a fact without storing it

The old rule head `assert` without the exclamation mark meant a deduction.
Here the name is a consequence of the person's name. Change the source and
the next read follows it. Use the people from the first concept example.

```yaml 0.5
concept!: &display-name
  with:
    name: { description: Display name, the: xyz.tonk.display/name, as: text }
rule!:
  assert: display-name
  when:
    - assert: person
      where: { this: ?this, name: ?name }
```

```clj
(concept :person/name :the xyz.tonk.person/name :as text)
(concept :display/name :the xyz.tonk.display/name :as text)
(rule (deduce (?p :display/name ?name))
  (?p :person/name ?name :in _))
(select (?p :display/name ?name))
```

## Remove a fact

The old blank in a write cleared a field. For Ann's known age, name
the fact to remove. Read the current value first if it can have changed.
To clear several values, read with a star and retract each intended fact.

```yaml 0.5
person!: { this: p:1, age: _ }
```

```clj
(concept :person/name :the xyz.tonk.person/name :as text)
(concept :person/age :the xyz.tonk.person/age :as natural)
(retract (p:1 :person/age 41))
(select (p:1 :person/name ?name :person/age (option ?age)))
```

The answer still names Ann. The age is absent. A blank in a read ignores
a value. It does not clear anything.

## Routes and custom elements

Keep the route entity and path. Replace the model pin with the full
concept name used by the converted library.

```yaml 0.5
route!: { this: id:route/move, path: "/move", concept: tonk:hub }
```

```clj
(concept :route/path :the xyz.tonk.route/path :as text)
(concept :route/concept :the xyz.tonk.route/concept :as entity)
(assert (id:route/move :route/path "/move" :route/concept :xyz.tonk/hub))
(select (id:route/move :route/path ?path :route/concept ?model))
```

An element's methods are keyed entries. Keep the original element entity
when moving an existing element. Here it is the address the old tool
assigned to this example. A name points to that address.

```yaml 0.5
element!: &demo-card
  description: A sample
  method: { connected: "(self) => self.focus()" }
```

```clj
(concept :name/referent :the db.name/referent :as entity)
(concept :element/description :the xyz.tonk.element/description :as text)
(concept :element/method :the xyz.tonk.element.method :as {text text})
(assert (id:demo-card :name/referent did:key:z6MkCUzEEtTpNPaZA2pcaj9ykc8VwgaPyoBeJS6EN1bbvy6k))
(assert (did:key:z6MkCUzEEtTpNPaZA2pcaj9ykc8VwgaPyoBeJS6EN1bbvy6k
         :element/description "A sample"
         :element/method {"connected" "(self) => self.focus()"}))
(select (?element :element/method {?name ?source})
  (id:demo-card :name/referent ?element))
```

Read getters, setters and attributes by entry too. For a display on the
same branch, use another view's output as a child. When the host chooses
a different branch, keep the host's `tonk-display` element and pass the
branch context explicitly. A view cannot infer it from the surrounding DOM.

## Rust callers

Start with [Dialog's changelog](https://github.com/dialog-db/dialog-db/blob/feat/notation-integration/CHANGELOG.md#unreleased)
for renamed and removed Rust APIs. Check the layer before translating a
Rust rule into text. A Rust premise with `Term::blank()` for its layer
reads across layers. Omitting the layer in notation reads memory. A
definition that needs the session must say so in its own conditions.

[Tonk's port](https://github.com/dialog-db/dialog-db/issues/2389) is in
progress. The 0.5 crates can still appear in a checkout during the move.

| If your code uses | Where to move the call |
| --- | --- |
| `tonk-notation` and `tonk-analyzer` | `dialog-notation` parses and checks the forms. Use `check_on` when definitions come from the branch. |
| `tonk-evaluator` | The shared [`tonk-document` implementation](https://github.com/tonk-labs/tonk/blob/feat/notation-0.6-editor/rust/tonk-document/src/lib.rs) checks with `Document::check`, reads with `Document::ask` and writes with `Document::commit`. |
| `tonk-template` and the old HTML renderer | Check markup with `dialog-html` policies. Use the HTML renderer for the result of `view/html`. |
| `tonk-schema` for an application's field definitions | Follow the new concept declarations and rules. The application's schema and Tonk's own repository metadata are separate concerns. |

## Check your move

Run `python3 scripts/check-notation.py ../dialog-db` from Tonk with
Dialog's `feat/notation-integration` beside it. The script checks the
new blocks, including the intended refusal, and verifies the MCP bundle.
It does not open a space. For a comparison, start with empty test spaces,
load the same facts and compare the answers after each commit.

The following comparisons used the published Tonk CLI 0.9.5 and a Dialog
0.6 in-memory branch. They compare values and subjects, independent of
output formatting.

| Pair | What to compare |
| --- | --- |
| Layers and display names | The all-layer reads find Ann, Zoe and Lee. In 0.6, memory alone misses Lee. The deduction carries the same names. |
| People and filters | Ann with age 41, Zoe without an age. Both the address and the name filter select Ann. |
| Tags and parts | Red and blue both survive. The two parts have the same keys and values, in one old row and two new rows. |
| Picks and formulas | Blue is the least tag and red the greatest. For five and two the sum is 7, difference 3, product 10 and remainder 1. Ann gives `ANN!` and her matching row gives 2.5 for half the weight. |
| Counter | Initialize to four, commit, increment once, then read five. |
| Task view | With Milk checked and Eggs missing the flag, compare the titles, checkbox state and form fields. The old directory wraps the rows in a display element. The new one spreads them. |
| Issue library | The same five fields and two separate dependency targets. |
| Retraction | Ann remains and her age disappears. |
| Route and element | The path stays `/move`. The hub pin becomes the model name. The connected method keeps its source. |

The view comparison checks the old rendered markup against the new view
data. It does not exercise a browser event or verify that the host mounts
the page. For that, open the page, submit a change and read it back.
