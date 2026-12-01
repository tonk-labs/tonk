# Design: what a report may contain

**Decision:** what a one-click report carries off the device.

**For:** cause (1), what is collected does not identify the cause, within
the limit that a person must know what they are sending.

Decided by the maintainer, 2026-12-01: a report carries identifiers the way
`/doctor` does, and the submission form says they will be included.

What "the way `/doctor` does" means in its code (`rust/tonk-ui/assets/doctor.mjs`):

- **Allowlist, not blocklist.** Each probe keeps only named fields (`pick`):
  account and device DIDs, profile and operator, each space's key and
  subject, profile names, provider, email, display name, build and version.
- **Secrets by name are redacted** (`redactDebug`, by a key-name pattern),
  so a field that looks like a credential is replaced, wherever it nests.
- **Error bodies are not copied**, because they can carry credentials; only
  status and status text go in.

For spans this rule fits naturally, since every field is named: a field
goes into a report only if its name is on the allowlist, and the allowlist
lives with the collector, not with the code that emits. A new field is held
back until someone adds it, which errs toward sending too little.

| field kind | in a report | why |
|---|---|---|
| tonk and dialog commits, build and page hashes, worker state | yes | ties the report to the source that ran |
| account, device, profile, operator and space DIDs | yes | as `/doctor`; needed to tell whose replica and which space |
| branch heads, revisions, block or node hashes, download mode | yes | the identifiers a test is rebuilt from (#861) |
| durations, outcomes, error variants, retry counts | yes | the timings and failures a test asserts |
| delegations, UCANs, invocation or receipt bytes, keys, tokens | no | they grant access; redacted by name as `/doctor` does |
| fact values, entity names, notation, view source | no | content; one diagnosed case did not need it |
| HTTP bodies, raw remote error text | no | can carry credentials |
| email, display name | ? `/doctor` includes them; a test does not need them; they would let us answer the person | |

Consequences to carry into the build:

- `docs/telemetry.md` gains a section for reports a person sends: what they
  carry, that the form lists it, and that nothing is sent without the click.
  Its "What is never sent" list stays true for analytics.
- The form shows what will be included, by category, before the click.
