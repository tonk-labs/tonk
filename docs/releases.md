# Release readiness

This is the observation phase. **Existing tag-triggered publishers still operate;
these reports do not enforce production release gates.** Do not interpret a green
report or Promotion preflight as a release. Full promotion is deferred until
installers/updaters use a protected channel manifest and a release App exists.

After these workflows land on main, use GitHub Actions → **Release readiness**.
Select main as the workflow branch, a full source SHA already on main (or leave
blank for the workflow commit), and an RC version such as `0.7.0-rc.1`. Stable
candidate preparation deliberately fails until staging receipts are implemented.
The selected source must contain the new release test launcher.

The workflow builds version-stamped Linux/macOS CLI and browser artifacts,
runs regression/MCP/packaging checks and ChatGPT authorization/session/packaging
contracts (`chatgpt`), and runs three browser E2E shards against
the selected CLI and browser bytes with retries disabled. The report is pinned
to source, controller, policy, run, attempt, version and artifact digests. It
rejects missing tests/shards, flakes, skipped checks and mismatched identities.
The required automated checks table reports ChatGPT contracts separately; missing
or failed contracts block readiness. This runs for every candidate at its exact
source SHA, independently of PR path filters. Native Desktop and real ChatGPT
connectivity remain outside the required manual checklist.

Open the Actions summary or download `release-candidate-<attempt>` and open
`index.html`. JSON records accompany the report. Initial runs remain blocked
until human verification exists; this is expected. Artifacts expire after 30
days. Rerun all jobs for a new attempt; partial reruns cannot combine old and new
evidence into a pass. Never manually edit report files to approve a candidate.

## Record running-product verification

Use disposable accounts and sanitized evidence. Install the candidate CLI
artifacts and serve the candidate browser artifact using an appropriately
configured test environment. Record the source/version, origins, platforms and
artifact identity in your evidence; checking current production or a Storybook
fixture does not verify this candidate. Automatic candidate deployment and
staging identity collection are not implemented yet.

Run **Record release verification** on main with the readiness run ID, group,
observed result (`passed`, `failed` or `blocked`), HTTPS evidence URL and notes.
The workflow checks the authenticated actor's current maintain/admin permission;
it does not accept a supplied reviewer name. Verify every item in a group:

| Group | Required observations |
| --- | --- |
| accounts | Create and activate; sign in/out and switch accounts; cancel/retry; delete only the disposable account. |
| spaces | Create/edit/reload offline; sync to a second actor; share/join/revoke; public/private visibility; preserve unrelated data. |
| cli | Install/update on Linux and macOS; linking approval, decline and timeout; tool join/read/write/restart/revoke. |
| visual | Compare signup, activation, settings, hub, sharing and linking in the running candidate on desktop and narrow screens against DESIGN.md. |

Manual evidence expires after 24 hours and binds to the exact candidate digest.
A newer failed/blocked observation replaces an earlier pass. Changed artifacts,
policy or run attempt require fresh verification. Do not rerun verification jobs;
create a new dispatch so the actor and observation are unambiguous. Each
verification run publishes an updated report; the original report is immutable.

**Promotion preflight** re-reads candidate artifacts and current reviewer
permissions and checks live repository policy. It always has publishing disabled.
Its policy audit can require elevated read access unavailable to GITHUB_TOKEN;
missing access blocks the audit. The empty App/custodian/cutover configuration in
`release/github/policy.json` intentionally prevents readiness for cutover.

## Trial and release of 0.6

Every build is one or the other, for the browser, the command line, the agent
peer and the hosted server alike. A trial leaves whatever an earlier release
wrote as it is, does not start in a browser that used one at the same address,
and in a browser reaches no service but the one it is served from, whichever
host that is. A release converts what it opens, for good, and reaches any.

The build says which it is, in `TONK_BUILD` where the code is compiled:
`release`, or anything unsaid for a trial. No line of code is edited for it.
With Nix it is a package's name: `tonk-cli-release`, `tonk-agent-peer-release`,
`tonk-ui-release` and `tonk-cloudflare-release-artifacts` are releases, and
every other package is a trial. The workflows that publish a tag, or a nightly
of `main`, name those. A pull request's preview, a pinned CLI (`cli-pin.yml`)
and whatever is built by hand are trials.

A nightly of `main` therefore converts, from the first merge of 0.6 into `main`
on. `scripts/release_builds.py` reads the workflows and `wrangler.toml`,
and fails when anything else says `release`, or when what publishes a release
does not.

The browser tests drive a trial in a pull request, which refuses to sign in
through another tonk, and a release for a push to `main` or a tag. To see the
whole sign-in on a branch before it is merged, start `test.yml` by hand with
`build` set to `release`; it publishes nothing. Locally, `test:e2e` drives a
trial, and a release this way:

```sh
nix build .#tonk-ui-release .#tests-e2e
export TONK_BUILD=release
export TONK_UI_TEST_ARTIFACT="$(nix eval --raw .#tonk-ui-release.outPath)"
export TONK_E2E_ARCHIVE="$(nix eval --raw .#tests-e2e.outPath)/tests-e2e.tar.zst"
export TONK_BIN="$(nix build --no-link --print-out-paths .#tonk-cli-release)/bin/tonk"
nix develop -c test:e2e
```

## Maintaining the contract

`release/flows.json` maps required flow groups to exact nextest test IDs and
Storybook journey IDs. Those IDs are navigation aids; Storybook's claimed status
is never accepted as release proof. The automated mapping covers selected parts
of each flow; the human checklist covers the broader behavior. Review additions
or deletions as changes to release coverage, not routine snapshot maintenance.

Run the focused checks with:

```sh
for test_file in scripts/tests/test-release-*.py; do
  PYTHONDONTWRITEBYTECODE=1 python3 "$test_file" || exit 1
done
python3 scripts/tests/test-cli.py
```

Do not disable the old publishers until the channel migration and full protected
promotion pilot pass. The intended single future path is main candidate →
approved staging deployment → verified staging receipt → approved stable
publication. Branch merges, fast-forwards and GitHub Release creation cannot be
made equivalent to that path by merely adding tag rules.

## Taking a library back

Deploying an older build again does not take back the library it installed in
spaces and profiles: the later library stays, and people are told that there is
an update. Revert the change in a new commit and deploy that.
