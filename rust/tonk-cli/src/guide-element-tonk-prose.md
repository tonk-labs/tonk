# `<tonk-prose>` — markdown editor

A ProseMirror-backed, Typora-style markdown editor: the document renders
rich, and the markdown syntax around the caret reveals itself for editing
and collapses when the caret leaves.

## Using it in a view

The library's `prose-editor` receives the versioned document as its text child.

```clj
(concept :prose/content :the io.gozala.prose/content :as text)
(concept :prose/edit :the xyz.tonk.prose/edit :as {:subject entity :content text})
(concept :prose/editor :the io.gozala.prose.content.view/editor :as {:html any})
(view/html (?doc :prose/editor
            [:prose-editor {:placeholder "Write something…"
                            :onchange (:prose/edit! {:subject ?doc :content .detail.content})}
             ?content])
  (?doc :prose/content ?content))
```

Keep the whole envelope on a change. Its version lets the editor recognize
its own edit when the stored value comes back. The rule in `tonk help events`
shows the write. The host element `tonk-prose` exposes the following API.

## Attributes

| Name | Meaning |
|------|---------|
| text / `content` | Bare markdown or the versioned envelope; text is the primary store-binding channel. |
| `value` | Bare markdown convenience channel; reactive after mount. |
| `readonly` | Presence locks the editor. |
| `placeholder` | Ghost text shown while empty. |
| `auto-focus` | Focus the editor on mount. |

## Events

| Name | `detail` |
|------|----------|
| `change` | `{ value, content }` — `value` is the markdown, `content` the versioned envelope. Fires after edits go idle (debounced); programmatic writes don't refire. |
| `ready` | `{ editor }` — once, after the editor mounts. |

The `value` property returns current markdown. The `content` property returns
the versioned envelope suitable for lossless store round-trips.

## Notes

- Inline syntax (`**bold**`, `*em*`, `` `code` ``, `[text](url)`), block
  syntax (`> `, `- `, `1. `, `## `, `---`), task lists, and images all
  convert as you type.
- Code blocks upgrade to embedded `<tonk-code>` editors when that element
  is defined on the page (see `tonk help tonk-code`); otherwise
  they stay editable plain text.
- Theming runs through `--tonk-prose-*` custom properties. Full API:
  `rust/tonk-prose/README.md`.
