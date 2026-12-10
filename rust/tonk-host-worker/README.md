# tonk-host-worker

The hosted agent's `/mcp`. The access service forwards `/mcp` to this worker
over the `MCP_WORKER` service binding, so the endpoint lives on the provider's
origin, which is the OAuth resource the authorization server issues tokens for.
Writes go through one space writer Durable Object per space and MCP session (see
`src/lib.rs` and `tonk_worker::mcp`).

Every pull request deploys `tonk-mcp-worker-pr-<N>` and binds it into
`tonk-access-service-pr-<N>` (`.github/workflows/publish.yml`). The
`wrangler.toml` name here, `tonk-mcp-worker-local`, is for `wrangler dev`;
deployments always pass `--name`. The bot's preview
comment gives the access preview URL, called `$PREVIEW` below.

## Manual end-to-end test

### 0. Check the deployment

```sh
PREVIEW=https://tonk-access-service-pr-<N>.<subdomain>.workers.dev

# 401, with the metadata link the client follows:
curl -si -X POST "$PREVIEW/mcp" | grep -i -E '^HTTP|^www-authenticate'
# WWW-Authenticate: Bearer resource_metadata="$PREVIEW/.well-known/oauth-protected-resource/mcp"

curl -s "$PREVIEW/.well-known/oauth-protected-resource/mcp"   # resource = $PREVIEW/mcp
curl -s "$PREVIEW/.well-known/oauth-authorization-server"
```

If `/mcp` answers `404 this deployment serves no /mcp`, the binding is
missing. If it answers `500 MCP_SESSION_SECRET unset`, the deploy step that
sets the secret did not run.

### 1. Have an account and a space on the preview

Open `$PREVIEW` in a browser, create an account (passkey), and create a space
with a little content. Passkeys are per origin, so this account exists only on
this preview.

### 2a. Claude Code

```sh
claude mcp add --transport http tonk-preview "$PREVIEW/mcp"
claude
```

1. Run `/mcp`, select `tonk-preview`, and choose Authenticate. A browser opens
   `$PREVIEW/authorize`, which hands off to `/settings/agent`.
2. Sign in with the passkey. Create or pick the agent, select the space and an
   access level (read, or read and write), and approve. The browser returns to
   Claude Code's callback and `/mcp` shows the server connected.
3. Ask: "List my Tonk spaces." Expect `tonk_list_spaces` to return the agent
   space marked `home: true` and the granted space with its name and access level.
4. Ask: "In <space>, list the concepts." Expect `tonk_query` with that space
   subject to succeed.
5. Ask: "In <space>, add a note titled hello." Expect `tonk_evaluate` to
   succeed with a read-and-write grant, and to come back as a tool error
   (`may only read`) with a read grant.
6. Check the write in the browser: reload the space on `$PREVIEW` and find the
   record. Then ask Claude to query it back.

To start over: `claude mcp remove tonk-preview`, then add it again.

### 2b. Claude.ai

1. Settings, Connectors, Add custom connector. Name `Tonk preview`, URL
   `$PREVIEW/mcp`. Add, then Connect.
2. The same approval as in Claude Code opens in a new tab: sign in, pick the
   agent, the space and the access level, approve. The tab closes and the
   connector shows as connected.
3. In a new chat, enable the connector from the tools menu, then repeat steps
   3 to 6 of Claude Code.

### 2c. ChatGPT, woken by a mention

Previews publish one MCP Event, `mention.created` (`tonk_worker::events`,
`src/subscription.rs`): a memo in a space that mentions a handle, such as a
comment on a highlighted passage tagging `@chatgpt`. Only deployments with
`MCP_EVENTS=on` offer it, which today is pull request previews.

1. In ChatGPT, add a custom connector (developer mode, or approved by a
   workspace admin) with URL `$PREVIEW/mcp`, connect it, and approve the
   preview space as in Claude Code. The plugin page lists `mention.created`
   beside the tools; rescan the connector if it does not.
2. Start a **Work** chat (web, or the desktop app with Cloud selected) and
   ask: "When @chatgpt is mentioned in <space> on Tonk, read the memo and
   the document it is on, then reply on the memo with memo/post." The
   worker logs `watching @chatgpt` once the callback answered its signed
   challenge.
3. In `$PREVIEW`, open a document in that space, highlight a passage and
   comment `@chatgpt what does this claim?`. Within about ten seconds the
   worker logs `delivered evt_…`, and the chat starts a run.
4. Expect one reply on the memo. Ask ChatGPT to stop watching; the worker
   logs `unsubscribed`.

A subscription reads as the connection that subscribed, every ten seconds,
so it stops by itself when that connection loses read access to the space,
when it expires (24 hours unless refreshed), or when the callback answers
`410`.

### What to look for when something fails

- The preview's Workers logs (`tonk-mcp-worker-pr-<N>`, observability is on)
  show each `/mcp` request and the writer objects' errors.
- `401` after approval: the token did not verify. The body names why (a grant
  not issued by its space, a powerline addressed elsewhere).
- `404 unknown MCP session`: the session id did not verify for this token. The
  client should initialize again; if it does not, reconnect.
- A tool error with `PULL_FAILED` or `WRITE_NOT_LANDED`: the access service
  refused the writer's sync (an unprovisioned space, a revoked session or
  grant). A write answered `WRITE_NOT_LANDED` did not land.

## Local

Start `tonk-access-local` (see the `run-app` skill), build with
`worker-build --release` here, and serve with:

```sh
wrangler dev --var ACCESS_SERVICE_URL:<access url> --var MCP_SESSION_SECRET:dev
```

The automated equivalent of the manual test, natively against a local access
service, is `cargo test -p tonk-worker --features integration-tests --lib
hosted::mcp`.

## Not done yet

- Revocation is not checked by the front. The access service checks every
  chain at each sync, and every query pulls and every write pulls and pushes,
  so a revoked session or grant fails at its next call. A read served while a
  write holds the lock skips the pull.
- No SSE, no assets, no read caps.
- Dev, staging and production deploy `tonk-mcp-worker-dev`,
  `tonk-mcp-worker-staging` and `tonk-mcp-worker` before the access service
  and bind them as `MCP_WORKER`; the deploy then checks that `/mcp` answers an
  unauthenticated request with 401.


## Chat-scoped guests

Use the access-service origin plus `/mcp/guest` as the custom MCP URL
in ChatGPT, with OAuth and dynamic client registration. The code exchange
does not require a Tonk account. This endpoint accepts passlinks issued by
that access service. The join receipt shows the space and access level and
offers Leave. A new chat starts with no space access. Replacing a guest
connection or letting its 24-hour credential expire requires joining again.

Run the packaged acceptance test from `tests/e2e/hosted-agent` against a
PR preview with a test inbox:

```sh
TONK_E2E_ORIGIN=https://<preview-host> node --test --test-timeout=420000 guest.test.mjs
```

The test drives a real owner through the browser and supplies ChatGPT-style
chat metadata through an MCP client. To verify ChatGPT itself, connect the
preview endpoint, give one chat a preview write passlink, then ask a second
chat on that connection to read and edit the same space using only its DID.
Return to the first chat, select Leave on the receipt, and repeat both calls.
