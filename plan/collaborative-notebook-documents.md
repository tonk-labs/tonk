# Collaborative notebook documents

The notebook keeps its block identities, ordering and live cells. Each block's Markdown is an Automerge text document. The browser and every evaluator edit the same document at the heads the writer observed.

## Work and acceptance

- Exercise a stale-head text splice through the ordinary transaction evaluator. Replaying an identified edit after a lost response must preserve both writers and leave the resulting heads unchanged.
- Project a block's text and heads together. Import legacy source deterministically, including an empty or fenced block. Preserve notebook membership and placement. Prevent old source assertions from becoming a second writable body.
- Bind the notebook editor to the projected version. While a save is in flight, retain subsequent typing and use its acknowledgement's local heads for the next save. Cover split, join, moves, deletion and a concurrent remote projection.
- Verify the installed notebook in two independent browser profiles with an agent editing through a delegated MCP connection. Exercise ordinary sync, a lost reply, read-only access and revocation. Confirm history attributes edits to the credential used and mutating fences still require deliberate execution.
- Exercise Dialog 0.5 corpus reads, stack command dispatch, and subscription delivery after rebasing the PR 972 foundation.

## Branch invitations

An invited agent should see only history reachable from the invited branch. A merge intentionally makes the merged changes reachable. New documents put each Automerge change in a branch record in the same publication as the new heads. A fresh peer walks dependencies from those heads and checks each change hash. Its existing revision and archive grants suffice. A shared local cell caches bytes for the owner. Downloads, history queries and the base of an edit use the branch's reachable document.

The native regression tests cover a cold repository, a known sibling head, branch merge and deterministic retries. The delegated CLI and native MCP worker tests exercise real grant chains against a local access service. Direct archive reads with an already-known sibling archive address remain outside the verified boundary. The existing archive grant applies to the space. Document-level tests cannot establish isolation at that lower layer. Measure hydration on a long editing history before enabling this by default.

## Integration status

The CLI and worker share the versioned splice command. The installed notebook projects each block's Markdown and heads together. A retry can repeat a text-only gesture with its original command identifier and time. The current writer stamp is the executing Tonk profile. Two independent delegated CLI profiles preserve their separate author DIDs after sync. The native agent-link worker publishes edits from two invitations and reads back the merged block. The two-browser test verified convergence and reload on the pre-rebase revision. On Dialog 0.5, run the mixed-client test against a matching browser and hosted MCP deployment with `TONK_E2E_ORIGIN=<origin> npm run test:notebook` in `tests/e2e/hosted-agent`. Set `TONK_NOTEBOOK_RECEIPT` to save the original heads, both changes and their authors, each single-change paragraph, and the merged read from a fresh MCP session. Revocation during an edit requires its own test.

The mixed-client test passed twice on the local release browser and hosted MCP Worker with a real OAuth grant. Each history entry had a distinct author and the same original parent. After a browser reload and an independent MCP connection, both returned the same merged paragraph and heads. The public Cloudflare deployment is a separate verification target.
