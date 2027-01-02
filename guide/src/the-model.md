# The model

In [the counter](./example.md) you can change the label on a button without assigning the counter a new identity. You can also change its count while no one has the page open. The distinction comes from what Tonk stores.

## Entities and relations

An **entity** identifies a thing. A **fact** relates an entity to a value. A **concept** names a relation and says which values fit. Many counters can share the same count. The subject of the fact tells you which one to change.

```clj
(concept :counter/count :the demo.counter/count :as integer)
(assert (counter:desk :counter/count 2))
(assert (counter:door :counter/count 2))
(select (?counter :counter/count 2))
```

This question finds both subjects. Give the desk a new count and the door still matches. Use an entity as a value when another fact should point to that exact counter.

## Rules and interaction

A rule can deduce a fact from other facts. A **view** is such a rule. It gives a subject a value containing markup. A button in the markup can carry a **command**. When someone presses the button, its command supplies a fact that a rule can act on.

```mermaid
flowchart LR
  count[Stored count] --> view[Button view]
  view -->|click| command[Increment command]
  command --> rule[Read count and add one]
  rule -->|assert| count
```

The user supplies the click. Simply asking for the view cannot start another increment. To diagnose a stale button, ask for the stored count first, then the view, then check the rendered page.
