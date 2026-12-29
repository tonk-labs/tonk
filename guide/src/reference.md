# Reference

Run `tonk help notation` for a worked tour. Use `tonk show` to compare names and types with the space you have open.

| What you want | Form |
| --- | --- |
| Give a relation a short name and a type | `concept` with `:the` and `:as` |
| Write or remove a fact | `assert` or `retract` |
| Find facts | `select` with a pattern and any further conditions |
| Require two values to agree | Repeat a variable |
| Keep an answer with a missing value | `option` |
| Exclude an answer when a condition holds | `unless` |
| Keep or read several values | Append `*` to the relation |
| Derive an answer | `rule` with `deduce` |
| Make markup | `view/html` |
| Invoke a command | Append `!` to the command name |

## Read the counter without installing a definition

```clj
(select (:memory claim-one {:the :demo.counter/count :of counter:desk :is ?count}))
```

The claim uses the full attribute. For the equivalent question using the short name, include its definition in the document.

```clj
(concept :counter/count :the demo.counter/count :as integer)
(select (counter:desk :counter/count ?count))
```

See `tonk help views` for rendering, `tonk help events` for interaction and `tonk help routes` for page selection.
