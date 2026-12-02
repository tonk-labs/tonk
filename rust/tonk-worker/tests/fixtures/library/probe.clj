; probe.yaml in the notation: the same concepts and attributes, without
; `probe/legacy`. See probe.yaml.

; A probe item.
(concept (probe/item ?i label: ?label)
  ; The item's label.
  (xyz.example.probe/label of: ?i is: ?label as: :text cardinality: :one))

; An item its label tags.
(concept (probe/tagged ?i tag: ?tag)
  ; The tag.
  (xyz.example.probe/tagged of: ?i is: ?tag as: :text cardinality: :one))

; An item's label tags it.
(rule (probe/tagged ?i tag: ?tag)
  (probe/item ?i label: ?tag))
