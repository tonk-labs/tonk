; issue: work items, from tonk's rust/tonk-core/assets/library/issue.yaml.

(concept :issue/title @description "Issue title." :the io.gozala.issue/title :as text)

(concept :issue/description @description "Description of the issue." :the io.gozala.issue/description :as text)

; Type of issue represented by an entity acting like a category.
; While it is open ended and you can have any kind of isues we recognize following ones
;
; :bug     - Something broken than needs fixing
; :feature - New functionality
; :task    - Work item (tests, docs, refactoring)
; :epic    - Large feature with subtasks
; :chore   - Maintenance (dependencies, tooling)
(concept :issue/type @description "What type of issue it is." :the io.gozala.issue/type :as entity)

; Priority for the issue as an entity we recognize following
;
; :critical - Security, data loss, broken builds
; :high     - Major features, important bugs
; :medium   - Nice-to-have features, minor bugs
; :low      - Polish, optimization
; :backlog  - Future ideas
(concept :issue/priority @description "How urgent it is: critical, high, medium, low or backlog." :the io.gozala.issue/priority :as entity)

; Status of this issue we recognize following
;
; :open
; :fixed
; :progress
; :canceled
(concept :issue/status @description "Where it stands: open, progress, fixed or canceled." :the io.gozala.issue/status :as entity)

(concept :issue/blocks @description "An issue that can't start before this one is done." :the io.gozala.issue/blocks :as entity)

(concept :issue/item @description "Work items with priorities, types, labels, and dependencies." :the io.gozala.issue/item
  :as {:title text :description text :type entity :priority entity :status entity})
(rule (deduce (?issue :issue/item {:title ?title :description ?description :type ?type
                                   :priority ?priority :status ?status}))
  (?issue :issue/title ?title
          :issue/description ?description
          :issue/type ?type
          :issue/priority ?priority
          :issue/status ?status))

; An issue by the name an address and a cell call it: `/issue`,
; `i:1@issue`, `(select (?issue :tonk/issue {:title ?title}))`.
(concept :tonk/issue @description "An issue, as an address and a notebook name it." :the xyz.tonk/issue
  :as {:title text :description text :type entity :priority entity :status entity})
(rule (deduce (?issue :tonk/issue {:title ?title :description ?description :type ?type
                                   :priority ?priority :status ?status}))
  (?issue :issue/item {:title ?title :description ?description :type ?type
                       :priority ?priority :status ?status}))
