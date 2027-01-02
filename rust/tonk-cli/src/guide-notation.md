# Tonk notation

A document is a sequence of forms. Read a file with `tonk eval tasks.clj` or send its contents as the MCP `document`. Use a practice space for these examples. Each block includes the declarations it needs. If you only want to ask a question about existing data, first check the installed names. Leave definitions and writes out of read-only requests.

## Start with a fact

```clj
(concept :task/title :the demo.task/title :as text)
(concept :task/done :the demo.task/done :as boolean)
(assert (task:one :task/title "Buy milk" :task/done false))
(task:one :task/title ?title :task/done ?done)
```

Read from left to right. The subject `task:one` identifies a task. The relation `:task/title` says what we know about it. The text after that is the value. The second pair gives another fact about the same subject. The last line asks for both.

A concept gives a short name to a relation. The name after `:the` identifies the stored relation across documents. Use your own domain for new data. Check the exact domain of an existing relation before writing. A relation with the same last word in a different domain can hold unrelated facts.

## Values and variables

- `"task:one"` is text. `task:one` is an entity. Save an entity as the value to refer to it from another fact.
- `true` and `false` are booleans. `3` is an integer. The concept declares the expected type after `:as`.
- A record puts named members between braces. A tuple puts values in order between square brackets.
- A question mark begins a variable. Two occurrences of the same variable in a question must agree. Each `_` ignores a value independently.
- A semicolon starts a comment through the end of the line.

Check the spelling of a relation if the checker says no concept declares it. This example deliberately omits the declaration.

```clj error="is a relation no concept declares"
(?task :missing/title ?title)
```

## Find the schema before editing

Use `tonk show` in the CLI. To inspect stored concept definitions directly, ask for their claims. Keep the exact entity identifiers in the answer.

```clj
(:memory claim-many {:the :dialog.concept/value :of ?claim :is ?definition})
```

A claim names the layer, attribute (`:the`), subject (`:of`) and value (`:is`). For example, read the elected repository name per subject from memory.

```clj
(:memory claim-one {:the :xyz.tonk.repo/name :of ?repo :is ?name})
```

## Refer to another entity

```clj
(concept :task/title :the demo.task/title :as text)
(concept :task/owner :the demo.task/owner :as entity)
(concept :person/name :the demo.person/name :as text)
(assert (person:al :person/name "Al"))
(assert (task:one :task/title "Buy milk" :task/owner person:al))
(query (deduce (?task :my/owned {:title ?title :owner ?owner}))
  (?task :task/title ?title :task/owner ?owner)
  (?owner :person/name "Al"))
```

The fact after `deduce` is what each answer looks like, and the conditions follow it. Its name is one of your own and needs no declaration, and nothing is kept: write `rule` instead of `query` and the fact holds for every reader. The first condition finds the tasks, and the second limits them to owners named Al. Two people can have that name. To restrict the read to one, use the exact entity where the first condition has `?owner`. A fact by itself is a question too: it answers with the facts it finds. Changing Al's name leaves the reference intact.

## Give a name to an entity

A Tonk bookmark is a stored reference. The library uses `db.name/referent`.
To give a task a name, write on the name entity. To follow it, join the
returned entity with the task's title.

```clj
(concept :name/referent :the db.name/referent :as entity)
(concept :task/title :the demo.task/title :as text)
(assert (id:next :name/referent task:one))
(query (deduce (?item :my/next ?title))
  (id:next :name/referent ?item)
  (?item :task/title ?title))
```

Changing the referent changes where the bookmark points. It leaves the
old task intact. To remove the bookmark, retract its current referent.

```clj
(concept :name/referent :the db.name/referent :as entity)
(retract (id:next :name/referent task:one))
```

## Change one fact

```clj
(concept :task/title :the demo.task/title :as text)
(concept :task/done :the demo.task/done :as boolean)
(assert (task:one :task/title "Buy oat milk"))
(task:one :task/title ?title :task/done (option ?done))
```

A plain assertion replaces the value of that relation on that subject. It leaves the done flag alone. An ordinary read of a relation with competing values after sync returns the elected value.

## Keep several values

```clj
(concept :task/tag :the demo.task/tag :as text)
(assert (task:one :task/tag* "errand"))
(assert (task:one :task/tag* "shopping"))
(task:one :task/tag* ?tag)
(task:one :task/tag* (max ?last))
```

The star on a write adds a value alongside the others. The star on a read asks for every value. Here `max` picks the greatest tag by value. Use `min` for the least. To remove just one tag, name the fact to retract.

```clj
(concept :task/tag :the demo.task/tag :as text)
(retract (task:one :task/tag* "shopping"))
(task:one :task/tag* ?tag)
```

## Missing, false and absent from the answer

```clj
(concept :task/title :the demo.task/title :as text)
(concept :task/done :the demo.task/done :as boolean)
(?item :task/title ?title :task/done ?done)
(?item :task/title ?title :task/done (option ?done))
(query (deduce (?item :my/open ?title))
  (?item :task/title ?title)
  (unless (?item :task/done true)))
```

The first question requires both facts. The second keeps a titled item even if it lacks a flag. The third excludes completed items, so a missing flag and an explicit false both qualify. To require false, match `false` directly. There is no stored null to write when clearing a fact.

## Read the right layer

```clj
(concept :replica/subject :the dialog.replica/subject :as entity)
(?replica :replica/subject ?subject :in :session)
```

An ordinary stored fact is read from `:memory` by default. Tonk supplies the current replica's subject in `:session`. Check the library definition when a question that looks right comes back empty.

A command passes through `:channel`. Use `:in _` to read in any layer:
each layer that holds a value answers with its own. A name with a star
answers with each value once, whichever layers hold it.

```clj
(concept :task/title :the demo.task/title :as text)
(task:one :task/title ?title :in _)
(task:one :task/title* ?title :in _)
```

## Count and gather

```clj
(concept :task/title :the demo.task/title :as text)
(concept :task/owner :the demo.task/owner :as entity)
(assert (task:one :task/title "Buy milk" :task/owner person:al))
(assert (task:two :task/title "Call Ada" :task/owner person:al))
(query (deduce (my:list :my/tasks (count ?task))) (?task :task/title _))
(query (deduce (?owner :my/tasks {:count (count ?task) :titles (distinct ?title)}))
  (_ :task/owner ?owner)
  (?task :task/owner ?owner :task/title ?title))
```

`count` in the fact after `deduce` says how many different values there are, and `distinct` gathers them in a set. `max` and `min` take the greatest and the least. The other variables of the fact say what each answer is counted for, so the second question gives one answer for each owner. Its first condition says which owners there are, since a count over nothing is `0`.

## Derive a record

```clj
(concept :task/title :the demo.task/title :as text)
(concept :task/done :the demo.task/done :as boolean)
(concept :task/open :the demo.task/open :as {:title text})
(rule (deduce (?item :task/open {:title ?title}))
  (?item :task/title ?title)
  (unless (?item :task/done true)))
(?item :task/open {:title ?title})
```

The rule supplies an open task for each title that meets its conditions. Ask for the derived relation just as you would a stored one. Change the underlying facts to change which answers follow.

Write those facts, not the record. A record you assert yourself is stored beside the rule and supplies none of them. When one of its fields is written later, the rule still lacks the others, and the old record stays the answer. This holds for each concept with a rule that derives it, `:tonk/task` among them.

```clj
(concept :task/title :the demo.task/title :as text)
(concept :task/done :the demo.task/done :as boolean)
(assert (task:two :task/title "Call Ada" :task/done false))
```

## Send a command

```clj
(concept :task/done :the demo.task/done :as boolean)
(concept :task/toggle :the demo.task/toggle :as {:item entity})
(rule (_ :task/toggle! {:item ?item})
  (?item :task/done ?done)
  (?done boolean-not ?next)
  (assert (?item :task/done ?next)))
(assert (task:one :task/done false))
(:task/toggle! {:item task:one})
```

The exclamation mark invokes the command. Its record carries the item to change. The rule matches that invocation, reads the flag, computes its opposite and asserts the new value. Repeating this command can undo the change. Check the flag before retrying a lost response.

## Compute a value

```clj
(concept :counter/count :the demo.counter/count :as integer)
(concept :counter/increment :the demo.counter/increment :as {:subject entity})
(rule (_ :counter/increment! {:subject ?this})
  (?this :counter/count ?old)
  ([?old 1] math-sum ?next)
  (assert (?this :counter/count ?next)))
(assert (counter:desk :counter/count 0))
(:counter/increment! {:subject counter:desk})
```

The list before `math-sum` holds the two numbers to add. The result binds `?next`. The rule needs an existing count. For an example of a command that creates its subject, see `tonk help events`.

## Filter by a calculation

```clj
(concept :task/title :the demo.task/title :as text)
(query (deduce (?item :my/length ?length))
  (?item :task/title ?title)
  (?title text-length ?length)
  (?length > 10))
```

The formula binds the length. The comparison keeps only titles longer
than ten. Each answer is the fact after `deduce`.

## Seed a default once

A rule can supply a bookmark only when none is stored. The command carries the proposed target.
Its subject is the name.

```clj
(concept :seed/name :the xyz.tonk.seed/name :as {:entity entity})
(concept :name/referent :the db.name/referent :as entity)
(rule (?name :seed/name! {:entity ?target})
  (unless (?name :name/referent _))
  (assert (?name :name/referent ?target)))
(assert (id:next :seed/name! {:entity task:one}))
```

The rule writes a fact. If the user has pointed the bookmark at another
task, sending the seed again preserves that choice.

## Present the result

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
(?item :task/row ?row)
```

The view is stored as `demo.task.title.view/ui`, so a page that shows a `demo.task/title` draws it: open `/task/title` in the space. The markup is in the answer's `:html` member. Each handler has the item for its own row. Reading the row does not invoke the command. See `tonk help views` for lists and nested views and `tonk help routes` for choosing which view to show.
