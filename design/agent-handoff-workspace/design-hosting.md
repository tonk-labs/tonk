# Design: where the server runs

**Problem it serves.** Teammates on their own machines work in one
workspace (use case 1), and each connects their own agent to it (use case 3).
Today the server listens on localhost on one machine.

Claim ids refer to the [claims ledger](claims.md). The workspace is one Dialog
repository on one server; replicas on each machine are a separate column
for contrast.

| Decision: where the one server runs, and how members reach it | | | | | |
|---|---|---|---|---|---|
| criterion \ approach | **Tailscale Funnel**: the server on Jack's machine, published at a public `https://<machine>.<tailnet>.ts.net` | **ngrok**: the server on Jack's machine, through an ngrok tunnel | **Tailnet only**: the server on Jack's machine, reachable inside a tailnet that teammates join | **Small cloud host**: the server in a container on a VM with a disk, on a domain | **Replica per machine**: each teammate runs a server; replicas sync through a Dialog remote |
| teammates' browsers (use case 1) | 🟢 any browser, public HTTPS | any browser; ? whether ngrok's free plan shows its warning page before every browser visit (H8) | 🟡 each teammate installs Tailscale and joins Jack's tailnet, or is shared the node | 🟢 any browser, public HTTPS | 🟢 local |
| agents' MCP clients (use case 3) | 🟢 Claude Code on any machine; a cloud-hosted agent too, since the URL is public | 🟢 Claude Code on any machine; cloud agents too | 🟡 only agents running on a tailnet machine; no cloud-hosted agents | 🟢 any | 🟡 each agent connects to its owner's replica |
| a stable URL (invite links and agents' MCP configs embed it) | 🟢 the machine's name in the tailnet, fixed | ? a fixed domain needs ngrok's one free static domain or a paid plan (H9); otherwise every restart re-invites everyone | 🟢 fixed | 🟢 fixed | n/a |
| HTTPS (secure cookies; passkeys later) | 🟢 a certificate Tailscale manages | 🟢 ngrok's | 🟡 HTTPS only with Tailscale certificates turned on | 🟢 needs a certificate set up, for example by a reverse proxy | n/a |
| available when Jack's laptop sleeps or is offline | 🔴 not available | 🔴 not available | 🔴 not available | 🟢 runs on its own | 🟢 each works locally; changes meet when both are online |
| where the data lives | Jack's disk | Jack's disk; traffic passes through ngrok | Jack's disk | 🟡 a VM at a provider, on its disk, with no backup unless set up | every machine |
| exposed to the internet | 🟡 publicly reachable; sign-in is the only gate | 🟡 the same | 🟢 only to the tailnet | 🟡 the same | n/a |
| setup | `tailscale funnel` on an installed Tailscale (installed here); Funnel enabled in the tailnet's policy; ? whether Jack's tailnet allows it (H7) | `ngrok http` on an installed ngrok (installed here) and an ngrok account | Tailscale, installed here; each teammate's own Tailscale | 🟡 a provider account, a domain, a Linux build in Docker (installed here), deploy and restart scripts | 🔴 remotes, sync, and merging concurrent edits of tldraw records into one table, none of which exist in the clone |
| the tldraw licence (F11) | ? whether a key is needed for an internal test served on a public URL, and what tldraw shows without one (H6) | same | same | same | n/a |

**Decided** (Jack, 2026-12-08): Tailscale Funnel from Jack's machine for
the first test, if H7 holds. It gives a fixed public HTTPS URL that both browsers and any agent
can reach, with tools already installed and no new account. Its cost is
that the workspace is up only while Jack's machine is. That is acceptable
for scheduled test sessions, and is the reason to move to a cloud host if
the test outgrows them. The server binds to localhost either way, so
moving it changes no code. ngrok is the fallback if Funnel is not allowed
on the tailnet, with H8 and H9 checked first.

## Checks, 2026-12-08

- **H7 confirmed.** Funnel is allowed on this machine: ports 443, 8443 and
  10000, with a certificate for its `ts.net` name. Nothing is served yet.
- **H6 refuted.** Without a key, tldraw treats any HTTPS address other than
  loopback as production when the bundle is a production build, which ours
  is. It hides the canvas 5 seconds after load and sends the page's full
  URL, fragment included, to `cdn.tldraw.com`. This applies to every
  column with HTTPS on a real hostname: Funnel, ngrok and a cloud host. It
  does not apply to plain HTTP, which tldraw treats as development on any
  host. Checked by running tldraw's own licence code offline, not by
  serving the workspace: serving it on the tailnet for the check was
  refused by the session's permission check.

So hosting now waits on a canvas decision. tldraw's own documentation
(F20) defines development technically: not HTTPS, a loopback host, or
`NODE_ENV` other than `production`, and says the SDK works without a key in
development. A build with `NODE_ENV=development` is therefore a documented
mode, not a defeat of the check. Whether an internal team test is a use
the licence allows without a key is not settled by the pages read (the
licence text itself returned 404), and is Jack's call. The other routes are
a trial key (F18) or a different canvas.
