# Design: where a report lands and who reads it

**Decision:** where a one-click report is stored, how sending it is
authorized, and how an agent gets to it.

**For:** cause (2), what is collected does not reach us; and the success
criterion, that an agent handed a report can write a failing test from it.

Proposed by the maintainer, 2026-12-01: a new space for user reports, with
access delegated to our service DIDs. Registered accounts get a capability to
report an issue. The provider of that command attaches the report to the
space as an asset (a blob) and creates an issue that links to it.

What exists for it: blobs in a branch's blob store
(`rust/tonk-worker/src/router/blob.rs`), the `issue` library
(`rust/tonk-core/assets/library/issue.yaml`), commands with providers
(the `commands-not-routes` and `target-agnostic-providers` skills), and agents
reading spaces through the Tonk connection, as this topic did with
tonk-team.

| criterion \ approach | G. Reports space, `report` capability signed by the account (as proposed) | G1. As G, signed by a report key: when the worker is healthy the account delegates only `report` to a key the service worker's JavaScript holds (WebCrypto, not extractable), so a report can be signed without the Wasm | G2. As G, plus an unsigned plain-JS path to the same service for when signing is not possible, rate-limited |
|---|---|---|---|
| an agent can read a report and its issue | 🟢 a tonk space, read through the Tonk connection | 🟢 as G | 🟢 as G |
| reporters cannot read or change each other's reports | 🟢 they hold a capability to report, not access to the space | 🟢 as G | 🟢 as G |
| works when the worker's Wasm is what failed | 🔴 the account's keys are held and used by the worker's Wasm (`rust/tonk-worker/src/credential.rs`); a Wasm that does not start cannot sign | 🟢 the JS glue signs with the report key | 🟢 unsigned path |
| works when sync is what failed | 🟢 the service writes the space, not the reporter's replica | 🟢 | 🟢 |
| covers people with no registered account, and failures before registration (first boot, onboarding) | 🔴 excluded | 🔴 excluded, unless a guest key can be granted `report` too ? | 🟢 |
| abuse | 🟢 one account, one sender; limit per account | 🟢 as G, limit per delegated key | 🟡 an open endpoint; limit per address only |
| one path to build and test | 🟢 | 🟡 one path, plus the delegation step and key storage in JS | 🟡 two paths |
| a report sent days later, after the person reopens the app | ? | ? the delegation's expiry bounds it | ? |
