# Glossary

A **fact** relates an **entity** to a value. An entity has a stable identifier,
such as `task:one`. An **attribute** names what the fact says about it.
A **concept** names a relation and declares a type for its values.

```clj
(concept :task/title :the demo.task/title :as text)
(assert (task:one :task/title "Read the guide"))
(select (?item :task/title ?title))
```

The **assertion** writes a text value. A **retraction** removes a fact from
current answers. A **pattern** matches facts. A **variable** such as `?item`
stands for a value the pattern finds. A **join** requires a shared variable
to agree across patterns.

A **record** has named members. A **tuple** has ordered entries. A **rule**
can deduce a record from several facts. A **view** derives markup in a record's
`:html` member. A **handler** describes the command to send for an event.
A **command** is a request for action. Its **effects** can change stored facts.

A **layer** tells you where to look. Stored facts normally come from `:memory`.
A host can supply temporary facts in `:session`. See `tonk help notation`
for how to read them.
