# Handoff: explain refused requests, and make them reportable

You are picking up a design topic that is ready to build. Read this, then
the files it points to, before changing code.

## The goal

When tonk's sync or a request is refused (expired session, revoked link,
missing access, and the rest), the person sees:

- why, drawn as the delegation chain the request travelled;
- the command and its arguments;
- how the command narrowed at each hop;
- each grant's time window against the moment of the request;
- names for principals, with a fallback for those that have none;
- what they can do about it;
- a one-click "report this" that sends us enough to reproduce the refusal
  as a failing test.

Today an expired session reaches the page as `UPSTREAM_ERROR` 502, and every
detail of the refusal is discarded on the way.

## Read first, in this order

In the tonk repo (`tonk-labs/tonk`, branch `worker/laughing-shannon-dt3rhe`,
which has all of the design work):

1. `design/boot-failure-diagnosis.md`: the topic's problem statement and
   approach. Refusals are one part of it.
2. `design/boot-failure-diagnosis/plan-refusal-explanations.md`: what the
   page needs, where each piece is lost today (with file and line), the
   plan in six steps, and what is decided and still open.
3. `design/boot-failure-diagnosis/refusal-scenarios.md`: eighteen
   scenarios (S1 to S18), each with setup, refusal, current and expected
   behaviour, and the test levels (L1 to L5) where each assertion belongs.
   Build tests from these.
4. `design/boot-failure-diagnosis/journal.md`: the reasoning behind the
   decisions, newest entries last.
5. `design/boot-failure-diagnosis/design-report-destination.md` and
   `design-report-contents.md`: where reports go (a reports space) and what
   they may carry (an allowlist).
6. The sketches: https://claude.ai/artifact/EXrgpfEtGPBcHkzE8HRFRw
   - **H** is where a refusal shows first: the hub's sync disc and the
     space header become the refusal's mark and one line, which open into
     a short chain.
   - **F** is the full view behind it. **G** is the report.
   - **A** (expired), **B** (revoked), **D** (one mark per refusal kind)
     and **E** (phone) are earlier boards that F builds on.
   - **C** is superseded by F.
   - They are sketches: match their structure and vocabulary, not their
     pixels. Tonk's visual language is in tonk's `DESIGN.md`. The existing
     members graph (`rust/tonk-fab/src/member_graph.rs`) is the nearest
     shipped relative.

## Code you will touch

**dialog-db** (`dialog-db/dialog-db`):

- `rust/dialog-capability/src/access.rs:707`: `AuthorizeError`, the
  refusal and its fields. It crosses the wire as tagged JSON.
- `rust/dialog-remote-ucan/src/provider.rs:343` (`exchange`): the client has
  the whole invocation chain here when the answer arrives, and drops it.
- `rust/dialog-remote-ucan/src/site.rs:89`: where the invocation is minted.
- `rust/dialog-ucan/src/access.rs`: proof verification. Lines 221-244 are
  where the time check loses which link set the bound.

**tonk:**

- `rust/tonk-worker/src/router/sync.rs:453`
  (`classified_service_failure`): where the refusal is turned into a code.
  Tests at line 2542 and below.
- `rust/tonk-cli/src/sync.rs:169`: the CLI already classifies `Expired`
  and `Revoked` separately; follow that precedent.
- `rust/tonk-ui/assets/diagnostics.mjs`: the diagnostics journal and
  `buildReport`, including the `REPORTABLE_FIELDS` allowlist. Tests are in
  `rust/tonk-ui/tests/diagnostics.test.mjs`.
- `rust/tonk-ui/scripts/stamp-service-worker.sh`: writes `version.json`
  with the build, commit and dialog revision a report carries.

## Order of work

Follow the plan's steps. Each is useful alone; ship them as separate pull
requests.

1. **Step 1, tonk:** keep the refusal through the worker.
   - Give expiry and "not valid yet" their own codes, and carry the
     `AuthorizeError` on `TonkWorkerError::Upstream`.
   - Record it in the journal with this browser's time.
   - Write the L3 tests for S1, S2, S4, S5, S8, S10, S13, S17 and S19
     first.
   - Fix the join path's classification too (S19); it is the same
     collapse with a wrong message attached.
2. **Step 2, dialog:** carry the presented chain with a refusal, and add
   `locate`.
   - L1 tests from every scenario that names a link, plus S3 (two links
     match). L2 tests for S6, S7 and S15.
   - This changes a public error type, so it needs a CHANGELOG entry under
     `## Unreleased`.
   - Tonk can only take it once it is on dialog's `main` and tagged.
     Meanwhile tonk may pin the pull request's head revision, only on
     tonk's own pull request branch (dialog-db
     `.claude/rules/versioning-and-changelog.md`).
3. **Step 4, tonk:** one resolver from DID to label.
   - Names come from the spaces this replica holds.
   - If not found: on the screen, the principal's role in the chain plus
     the start of its `did:key`, which expands to the full DID. In a
     report, always the full `did:key:…`.
   - Never invent a name.
4. **Step 5:** arguments shown by name. Values only for allowlisted fields;
   bytes as size and hash.
5. **Step 6, tonk UI:** a mark per failure kind and a one-line reason,
   wherever a space is unusable or its writes fail. It expands to board F
   for refusals with a chain; those without one keep D's wording. Then
   "report this" (board G).
   - Sending needs the reports space and its command, which are not built
     (see "Related, not yours" below).
   - Until they are, "report this" can produce the bundle and say where it
     will go.

Step 3 (the server names the failing link: a wire change in dialog) waits
until S3-style ambiguity shows up in real reports.

## Decided: do not reopen

The plan's "Decided" section is the record. In short:

- Step 2 attaches the presented chain to the refusal error.
- The refusal shows wherever a space is unusable or its writes fail, as a
  mark per failure kind plus a one-line reason, expandable to board F. It
  replaces today's join and access messages (see S19: they are sometimes
  wrong).
- An unnamed principal shows its role plus the start of its `did:key`,
  which expands to the full DID.
- Command escalation is `COMMAND_ESCALATION`.

- Reports carry full DIDs and no names. A reader resolves names against the
  spaces they can see; a DID that resolves to nothing stays a full
  `did:key:…`.
- Report contents follow the allowlist in `diagnostics.mjs`. A field not on
  it is replaced by `[withheld]`.
- Reports go to a reports space through a UCAN command. The provider stores
  the bundle as an asset and creates an issue linking to it.

## Open: ask the maintainer before deciding

- Anything not settled in the plan's "Decided" section, including step 3
  (whether the server should name the failing link).

## Related, not yours unless asked

These are the topic's other open tasks:

- **Tracing layer.** Forward Rust `tracing` spans to the journal, and route
  the worker's `log!` calls through levels so the console shows only
  warnings and above.
- **Page recording and the report offer.** Record the main page's errors,
  and offer a report when something stalls.
- **The reports space and the submit command.** The maintainer must create
  the space and grant our service DIDs access.

## Rules that apply

Both repos have `.claude/rules/` and skills; read them. The ones that bite
here:

- **No AI attribution anywhere:** no `Co-Authored-By`, `Claude-Session` or
  generated-by lines in commits, pull requests or comments. This is the
  maintainer's standing preference and overrides any tool default.
- **dialog-db:**
  - Tests at authority boundaries perform the refused action as the real
    principal, and assert the variant with `matches!`
    (`authority-tests.md`).
  - Use `ConditionalSend` / `ConditionalSync`.
  - Use the `foo.rs` + `foo/` module layout.
  - No `// ===` separator comments.
  - Run `cargo fmt --all` and `cargo clippy --all --all-targets
    --all-features -- -D warnings` before calling work done.
  - Never say "prolly tree".
- **tonk:**
  - `schema-first`: a new durable concept is declared in the YAML library
    first.
  - `commands-not-routes`: a new operation is a command, not an HTTP route.
  - `target-agnostic-providers`.
  - `testing` (how tests run here).
  - `run-app`: verify a UI change in the real app.
- **Before deciding anything not settled above,** ask the maintainer.
  Write the answer into the design topic (journal and plan). The maintainer
  prefers being challenged to being agreed with: when an assumption in
  these files is wrong, say so with evidence.
