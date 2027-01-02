; meta: what branches a device holds and what they track. Read after core, whose
; `:replica/subject`, `:branch/name` and `:branch/replica` name dialog's own
; facts: these are tonk's, written to a repository's `meta` branch, and have
; names of their own here.
;
; Nothing is seeded: the worker writes these rows.

; A serialized `SiteAddress` a peer is reachable at. Zero or more, on the entity
; that `:held/profile` names.
(concept :peer/address @description "A serialized `SiteAddress` a peer is reachable at." :the tonk.dialog.peer/address :as bytes)

(concept :held/subject @description "The repository this replica is a view of." :the xyz.tonk.replica/subject :as entity)

(concept :held/profile @description "The peer holding it." :the xyz.tonk.replica/profile :as entity)

(concept :meta/replica @description "A peer's copy of a repository, derived from its profile and subject." :the xyz.tonk.meta/replica :as {:subject entity :profile entity})
(rule (deduce (?this :meta/replica {:subject ?subject :profile ?profile}))
  (?this :held/subject ?subject)
  (?this :held/profile ?profile))

(concept :track/name @description "The branch's name on this replica." :the xyz.tonk.branch/name :as text)

(concept :track/replica @description "The replica this branch lives on." :the xyz.tonk.branch/replica :as entity)

; A branch of a repository on this device, derived from its replica and name.
; Its revision is dialog's own fact, in the session.
(concept :meta/branch @description "A branch of a repository on this device, derived from its replica and name." :the xyz.tonk.meta/branch :as {:name text :replica entity :revision entity})
(rule (deduce (?this :meta/branch {:name ?name :replica ?replica :revision ?revision}))
  (?this :track/name ?name)
  (?this :track/replica ?replica)
  (?this :branch/revision ?revision :in :session))

(concept :branch/upstream @description "The branch a local branch follows." :the tonk.dialog.branch/upstream :as entity)

; The branch keeps its data, and `main` is recorded again each time the profile
; is read, so the mark stays when the branch's own record goes. One value.
(concept :branch/retired @description "The account this branch held was deleted: it is not listed or returned to." :the tonk.dialog.branch/retired :as boolean)

; One value: a second replaces the first.
(concept :replica/active-branch @description "The branch a replica is on." :the tonk.dialog.replica/active-branch :as entity)
