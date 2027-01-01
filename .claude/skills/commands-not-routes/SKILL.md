---
name: commands-not-routes
description: How to add an operation to the tonk worker — define a COMMAND (an entry in the list of commands + a registered provider + outcomes as facts), not a new HTTP route in router.rs. Use whenever about to add `.route(` to rust/tonk-worker/src/router.rs, a `reqwest` call to tonk-ui/src/api.rs, or a request/response DTO to tonk-worker-api for something a page or the FAB triggers.
allowed-tools: Read, Bash, Glob, Grep
---

# Commands, not routes

The worker's HTTP surface is pinned: `rust/tonk-worker/src/router/route_table.rs` lists every route, and `it_adds_no_http_routes_without_editing_the_pinned_table` fails when `router.rs` gains one. That is deliberate. The route table is the data plane (branch `query`, `transact`, `evaluate`, `blob`, `sync`, and a few identity/site probes); everything a user *does* is a command.

## Why

- A route is one handler reachable by one caller over one transport. A command is a fact: the FAB, a view, the CLI, a test, and another command can all assert it, and it rides the same `/transact` path everything else uses.
- A route answers with a response body one caller reads once. A command's outcome lands as facts on a branch the page already subscribes to, so every element showing that state updates, on every tab, with no polling and no "reshape the bar after the POST" code.
- Routes accumulate a parallel API in three places (`router.rs`, `tonk-worker-api`, `tonk-ui/src/api.rs`) that nothing keeps consistent. Commands live in one place: `tonk-schema`.
- Capability is a compile-time gate: a command only registers if `CommandEnv: Provider<C>`. A route has no equivalent.

Roughly half of today's 61 routes are commands wearing HTTP (`/api/account/*`, `/api/profile/{join,visit}`, `/api/repository/{repo}/{invite,membership}`, `/api/custody/*`, `/api/customer/*`). Do not add to that half; migrate from it when you touch it.

## What a command is

1. **An entry in the list of commands**, `commands!` in `rust/tonk-schema/src/command.rs`: the relation its record is sent on, whether an agent's document may send it (`Runs`, `Asks` or `Never`), and a type that holds its members.

   ```rust
   /// Revoke a member's access to a space.
   "xyz.tonk.member/expel", Asks =>
   ExpelMember {
       /// The member's own DID, which the membership is kept under.
       member: Entity,
   }
   ```

   Declare the same command in `rust/tonk-core/assets/library/`, in the file of the branch it is sent on. It is sent with a name that ends in `!`, `(:member/expel! {:member did:key:zExample})`, as one record in the `:channel` layer, so it is never stored.

2. **A provider** in the worker: `impl dialog_capability::Provider<C> for CommandEnv`, with `#[dialog_capability::provider]` above it. `execute` gets the command and reads everything else off `self`: the `AppState`, the origin repo and branch the command was sent on (`self.origin()`, and `may_target_space` when the command names a target space), and the originating client when a page effect is needed. Register the type in `command_providers()` in `rust/tonk-worker/src/router/command.rs` with `.command::<C>(surface)`, where the surface is `Profile`, `Space` or `Both`. The provider must compile for every target: see the `target-agnostic-providers` skill. `router/members.rs` (`Provider<PromoteMember>`, `Provider<ExpelMember>`) is a small complete example.

3. **A trigger.** Two forms, both already wired:
   - Declarative, in a view: declare the command as a concept in `rust/tonk-core/assets/library/` (`:tonk/pause-sync` in `profile.clj`), and send it from the form or button that asks for it: `[:button {:onclick (:tonk/pause-sync! {:space ?space :time .timeStamp})} "Pause"]`. A value the page knows and the view doesn't, such as what was typed, is read from the event, here `.timeStamp`; `tonk help events` lists more.
   - Programmatic, from a Rust element: build the command with `request(":tonk/invite", json!({…}))` and dispatch it through `window.tonk.transact(...)`. See `invite_claim_json` / `enable_sync_claim_json` in `rust/tonk-fab/src/logic.rs`.

4. **Outcomes as facts.** The handler asserts durable facts (a `MemberRole` stamp, a `Membership` row, an `Invitation`) or overlay facts (`state:*` entities for per-session, unreplicated state such as a refusal the share control echoes). The page reads them through the subscription it already has. If the page must be told something that no branch can carry (navigate, set title), post to `env.origin().client` as `tonk:join` does; do not invent a response body.

## When a route is actually right

- Raw data plane: bytes in, bytes out, no user intent (`blob`, `import`/`export`, `sync/*`).
- Something the service worker must answer *before* the page has a branch to subscribe to (`/api/identify`, `/api/site`, `/api/identity/root`).
- A debug/inspection surface (`/api/inspect/*`).

If you believe you have one of these, add it to `ROUTES` in `route_table.rs` in the same change and say in the PR why a command could not carry it. Reviewers will push back on "the UI needs a response".

## Checklist before writing `.route(`

- Is this triggered by a user or a page? Then it is a command.
- Does it need to answer the caller? Ask what fact the caller would subscribe to instead.
- Does it need the page to do something (navigate, open)? Post to the originating client from the handler.
- Is the same operation needed from the CLI? A command is asserted the same way from `tonk eval`; a route is not.
