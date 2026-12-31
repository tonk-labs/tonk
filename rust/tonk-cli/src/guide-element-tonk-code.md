# `<tonk-code>` — code editor

A CodeMirror 6-backed code editor with per-language syntax highlighting,
as a custom element. Language packs load on demand.

## Using it in a view

The host provides `tonk-code`. The converted space library calls its
editor `code-editor`. Use the element installed on your page.

```clj
(concept :snippet/source :the demo.snippet/source :as text)
(concept :snippet/edit :the demo.snippet/edit :as {:subject entity :source text})
(rule (_ :snippet/edit! {:subject ?snippet :source ?source})
  (assert (?snippet :snippet/source ?source)))
(concept :snippet/editor :the demo.snippet.source.view/ui :as {:html any})
(view/html (?snippet :snippet/editor
            [:tonk-code {:language "sql" :value ?source
                         :placeholder "Type here…"
                         :onchange (:snippet/edit! {:subject ?snippet :source .detail.value})}])
  (?snippet :snippet/source ?source))
```

The handler takes the snippet from the row and the new text from the
change event. The rule writes the text on that snippet.

## Attributes

| Name | Meaning |
|------|---------|
| `value` | Initial document; round-trips on the `value` property. |
| `language` | Language id (e.g. `javascript`, `sql`); resolves a lazily-loaded pack. A missing pack falls back to plain text. |
| `source` | Document URI used for LSP attachment. Without it the editor remains standalone. |
| `readonly` | Presence locks the editor (selection/copy still work). |
| `placeholder` | Ghost text shown while empty. |
| `line-numbers`, `active-line` | Toggle the gutter / active-line highlight. |
| `auto-focus` | Focus the editor after mount. |

## Events

| Name | `detail` |
|------|----------|
| `change` | `{ value, doc }` — fires on user edits only. |
| `ready` | `{ view }` — once, after mount (the CodeMirror `EditorView`). |
| `run` | Editor "run" affordance (Shift-Enter or Mod-Enter), carrying `{ value, doc }`. |
| `diagnostics` | LSP diagnostics, when a diagnostics provider is wired. |

## Notes

- Language packs are separate chunks fetched the first time a `language`
  is used; adding one is a build-time step (see
  `rust/tonk-code/README.md`).
- LSP requires both `source` and an ancestor `<tonk-diagnostics-provider>`;
  `language` supplies the LSP language id as well as highlighting.
- Theming/host integration mirror the other editors. Full API and the
  language-authoring recipe: `rust/tonk-code/README.md`.
