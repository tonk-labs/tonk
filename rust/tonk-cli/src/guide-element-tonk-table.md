# `<tonk-table>` — spreadsheet

An IronCalc-backed spreadsheet: live formulas, multiple sheets, and
selection/clipboard/undo semantics, as a self-contained custom element.
Two ways to hold its data — pick per use.

## Standalone (self-contained, no store)

The element's **text content** is the workbook. Bare CSV is the easy
seed; formulas ride as `=…` cell text:

```clj
(concept :workbook/name :the demo.workbook/name :as text)
(concept :workbook/preview :the demo.workbook.name.view/ui :as {:html any})
(view/html (app:workbook :workbook/preview [:tonk-table "Item,Qty,Total\nWidget,2,=B2*10"]))
```

Edits fire a debounced `change` event carrying `{ value, content }` —
`value` is the active sheet as CSV, `content` is a versioned envelope
(base64 workbook bytes + HLC) you can persist and feed back verbatim;
the element drops its own echo by the version. This is the same
one-attribute pattern as `<tonk-prose>`; good for embedding a table in a
document or a `board` card.

## Claims mode (individuated, store-backed) — the norm for a data app

Add a `subject` and the workbook lives in the store as **one claim per
sheet and per non-empty cell** (raw input only; values are recomputed on
every replica). Cells are addressable and concurrent editors merge at
cell grain. The library spreads sheet, cell, column and row-size views into hidden
containers under the grid. Here is the sheet creation handler alone. Use
the full table component for a live workbook.

```clj
(concept :table/name :the xyz.tonk.table/name :as text)
(concept :table/create-sheet :the xyz.tonk.table/create-sheet
  :as {:table entity :name text :order text :time natural})
(concept :table/grid :the xyz.tonk.table.name.view/ui :as {:html any})
(view/html (?table :table/grid
            [:tonk-table {:subject ?table
                          :oncreatesheet (:table/create-sheet! {:table ?table
                                                               :name .detail.sheetName
                                                               :order .detail.sheetOrder
                                                               :time .detail.time})}])
  (?table :table/name ?name))
```

To inspect the raw input of each stored cell, read the content relation.
A formula is stored as text. The grid computes the result.

```clj
(concept :cell/content :the xyz.tonk.table.cell/content :as text)
(select (?cell :cell/content ?content))
```

## Attributes

| Name | Meaning |
|------|---------|
| `subject` | Workbook entity → **claims mode**. Absent → standalone. |
| `content` / text | Standalone workbook: CSV, or the versioned envelope. |
| `value` | Standalone convenience channel: CSV for the active sheet. |
| `readonly` | Lock the grid (selection + copy still work). |
| `min-rows`, `min-cols` | Minimum rendered extent (default 100×26). |
| `auto-focus` | Focus the grid on mount. |

## Events (claims mode → bind each to a command)

`createcell` `{cellSheet, cellAt, cellContent, time}` · `editcell`
`{editCell, editContent}` · `clearcell` `{clearCell}` · `createsheet`
`{sheetTable, sheetName, sheetOrder, time}` · `renamesheet`
`{renameSheet, renameName}` · `createcolumn`/`resizecolumn`,
`createrow`/`resizerow` (sizing). Both modes emit `selectionchange`
`{sheet, at, from, to}`. Standalone emits `change` `{value, content}`.

## Programmatic control (`el.grid`, null until `ready`)

`setCell(at, content)` · `getCell(at)` · `addSheet(name?)` ·
`deleteSheet(name?)` (standalone only) · `setColumnWidth(col, px)` ·
`getColumnWidth(col)` · `setRowHeight(row, px)` · `getRowHeight(row)` ·
`insertRows`/`deleteRows`/`insertColumns`/`deleteColumns` · `select(at,
to?)` · `selection` · `toCsv()` · `serialize()` · `model` (raw IronCalc).
Every mutating method routes through the same commit path as typing, so it
repaints, emits events, and persists identically.

## Restyling

Three layers: `--tonk-table-*` custom properties (theming);
`::part()` on every structural element — `frame`, `formula-bar`, `body`,
`grid`, `column-header`, `row-header`, `cell` (state tokens `number` /
`error` / `selected` / `range`), `tab`, … ; and a `<style>` child
adopted into the shadow root for arbitrary rules (e.g. zebra rows). See
`rust/tonk-table/README.md` for the full contract.
