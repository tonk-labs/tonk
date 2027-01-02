---
name: schema-first
description: The library under rust/tonk-core/assets/library/ IS the schema. Every durable thing we store or render needs a documented concept declared there, and the Rust `derive(Concept)` structs follow it. Use whenever adding a `derive(Concept)` struct, an `Attribute` in domain.rs, or a new kind of fact — and whenever asking "where is X stored?"
allowed-tools: Read, Bash, Glob, Grep
---

# The schema is the library, not the Rust

`rust/tonk-core/assets/library/*.clj`, in dialog's notation, is the schema of
record. A Rust `derive(Concept)` struct is an *implementation* of a
declaration that belongs in one of those files, not a declaration in its own
right.

The two drift: some relations are written by Rust and declared nowhere, and
some declared concepts omit fields the Rust writes. Look before you trust
either:

```sh
grep -rn ":the xyz.tonk.device/" rust/tonk-core/assets/library/*.clj
```

## Why the library and not the Rust

- A name such as `:account/device-link` exists only where
  a `concept` line of the library declares it. A view, a command or a person can use a relation only once it is
  declared.
- The library carries the documentation. The comment above a concept, with a
  line for each field, is the only place the meaning of a fact is written
  down for someone who does not already know it.
- A fact with no declaration can never be shown by a view, only by
  hand-written Rust.
- One set of files to read beats grepping the structs of thirty.

## The rule

**Anything durable we store or render gets a documented concept in the
library.** Declare it there first; make the Rust match.

This holds even when nothing subscribes through the concept. The FAB
deliberately subscribes to raw `xyz.tonk.*` attributes rather than naming
concepts (see `tonk-fab/src/member_roster.rs:12-15` and four siblings) —
naming one would require per-space seeding and break against older seeds.
That is a fine reason for the FAB to read attributes. It is not a reason to
leave the concept undeclared: the declaration is the documentation and the
schema, independent of who queries through it.

## Which file

`rust/tonk-library/src/lib.rs` lists what each branch starts from:

- `SPACE`: `core.clj` and what is read after it. On the content branch of
  every space: members, sheets, views, invites.
- `PROFILE`: `profile.clj`, `profile-views.clj`, `profile-elements.clj`. On
  the profile's meta branch: the hub, the account's settings and the account's
  own facts, such as device links.

Put a concept in the file whose branch actually holds the facts.

## Fields

`text`, `entity`, `natural`, `integer`, `float`, `boolean` and `bytes` are the
types. `bytes` is what a sealed envelope declares: see `:secret/message` in
`profile.clj`.

A field that may be missing is `(option text)`. A required field that is
sometimes absent takes the whole row away, and what a view shows of it too.

Declare a relation for each field, and derive the record from them:

```clojure
; What the device is called.
(concept :device/title :the xyz.tonk.device/title :as text)
; When it was authorized.
(concept :device/created-at :the xyz.tonk.device/created-at :as natural)
; Why it was authorized, as an entity such as `case:device-link`.
(concept :device/reason :the xyz.tonk.device/reason :as entity)

; One device's authorization to act for this account.
(concept :account/device-link :the xyz.tonk.account/device-link :as {:created-at natural :title text :reason entity})
(rule (deduce (?this :account/device-link {:created-at ?created-at :title ?title :reason ?reason}))
  (?this :device/created-at ?created-at)
  (?this :device/title ?title)
  (?this :device/reason ?reason))
```

Rust then writes the relations, not the record.

## Never store an encoded copy of authority

A delegation is stored by retaining the chain:

```rust
branch.delegations().retain(UcanDelegation(chain)).perform(env).await
```

Dialog decomposes issuer, audience, subject, command and expiration onto the
delegation's own entity, so it is queryable. A hex or base58 copy in a
concept field is a second source of truth the prover cannot use.

The exception is an invite: `tonk_schema::command::Authorization` holds a
base58 chain because an invite is a delegation to *someone else* whose
rendered form is a URL — `proof` is the `?access=` parameter. Encoded is the
point there.

Note that a delegation's signed `meta` is **not** decomposed into facts; it
rides inside the envelope and cannot be queried. That is why
`xyz.tonk.device/reason` duplicates it as a fact.

## Checklist before adding a `derive(Concept)` struct

1. Does the library declare this? If not, write it first, with a comment
   that says what the concept and every field is.
2. Does the declaration list every attribute the Rust writes?
3. Is each field that may be missing an `(option …)`?
4. Is this authority that should be retained as a delegation instead?
5. Does `cargo test -p tonk-library` still pass?
