# A counter

Save each block as a separate document. The examples repeat the declarations they use so you can check each one on its own. Use a practice space for writes. For a file named `counter.clj`, run `tonk eval counter.clj`.

## Give the counter a value

```clj
(concept :counter/count :the demo.counter/count :as integer)
(assert (counter:desk :counter/count 0))
(select (counter:desk :counter/count ?count))
```

The subject is `counter:desk`. The short name `:counter/count` stands for the relation stored under `demo.counter/count`. The question binds `?count` to zero. Running this block again resets the counter.

## Count a click

```clj
(concept :counter/count :the demo.counter/count :as integer)
(concept :counter/increment :the demo.counter/increment :as {:subject entity})
(rule (_ :counter/increment! {:subject ?this})
  (?this :counter/count ?old)
  ({:of ?old :with 1} math-sum ?next)
  (assert (?this :counter/count ?next)))
(:counter/increment! {:subject counter:desk})
```

The last line sends a command. Its rule reads the old count, adds one and writes the sum on the same subject. A counter without a count fails the second line of the rule, so initialize it first.

## Put the button on a page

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
(select (counter:desk :counter/button ?button))
```

The answer contains markup in `:html`. The handler carries the identity of the counter whose value you see. Reading the view leaves the count alone. The `concept` line before the view stores it as `demo.counter.count.view/ui`, which is where a page looks for the view of a `demo.counter/count`. Open `/counter:desk@counter/count` in the space, click once and check the stored value.

```clj
(concept :counter/count :the demo.counter/count :as integer)
(select (counter:desk :counter/count ?count))
```

For a second counter give a different subject its own count. The same rule and view apply to both.
