# Tonk Trails

Trails runs the Tonk website's Rust worker inside a Manifest V3 extension.
Dialog stores the profile, spaces and annotations in the extension's IndexedDB.
The worker runs the website's routes in process and contacts the remote directly.
There is no Tonk CLI, native messaging host or local server to install.

## Try it

1. From a clean checkout, run `browser/build.sh` with the workspace Rust
   toolchain, the wasm32-unknown-unknown target, wasm-bindgen-cli matching
   Cargo.lock and Node.js 22 or newer. The generated runtime and library are ignored by Git.
2. Use Chrome 137 or newer with Ed25519 WebCrypto. In `chrome://extensions`,
   enable Developer mode, choose **Load unpacked** and select [extension](extension).
   For an existing installation from this directory, click **Reload** and reopen
   the panel. Pin Trails to the toolbar.
3. Click Trails on a web page. Open **Spaces → Sign in with Tonk**, approve
   **Tonk Trails** in the Tonk window and choose a space. **Refresh spaces**
   updates the account directory. You can also paste a complete **tonk.network**
   space passlink or create a space without signing in. Use write access for indexing.
4. Choose **Index page**, or select text and choose **Save annotation**. Open
   **Saved pages** to check the contents. The panel shows backlinks, shared
   references and BM25 matches for selected text. Hover or focus an inline ‡
   next to a shared citation to see its sources.
5. Trails follows the active tab across HTTP and HTTPS sites. Chrome may
   ask you to approve access to all sites after updating. If access is
   restricted, use **Extensions → Tonk Trails → Details → Site access**
   to choose which sites Trails can read. Chrome internal pages, protected
   pages and private tabs are excluded.

The panel, ‡ markers and previews follow the system light or dark theme.
**Auto-index** opts the current site into automatic saving in the named
space. Switching spaces does not redirect that grant. Stopping auto-indexing
leaves read-only previews available.

## Search

Enter a query under the space picker and press **Enter**. Search works even
when the current tab is inaccessible.

On an accessible page, **Similar pages** suggests up to five other pages
from the selected space. The current page can be unsaved. Rust extracts
up to 24 keywords, favoring title terms and recurring words. The Dialog
index ranks them with BM25 and requires at least two different words in
one field. The current URL is excluded. Reading alone does not save a page.

Select text to switch to **Related to your selection**. A floating ‡ shows
the match count beside the selection. Hover to preview or click to expand
the list. Clear the selection to return to page suggestions. Once you choose a
space, inline previews also work with the panel closed. Trails reads the
active page locally to find matches. It only saves pages you explicitly
index or annotate, or pages on sites you enable for auto-indexing.

Trails stores compressed posting lists in a separate region of the same
Dialog tree as the space’s facts. The first connected save builds the index
from the resolved pages and notes. Subsequent saves read the link graph,
the current page and its annotations, plus excerpts for connected pages.
The worker checks the old text against field fingerprints and updates only
affected posting blocks. Content-defined boundaries let other blocks keep
their existing hashes. A publication is a second commit conditional on the
source revision. After a sync merge the saving device retries once from
the resolved records.

The index exposes term hashes, positions, field fingerprints and references
to space readers. Rust scores matches using positional BM25, phrase scoring
and boosts for titles and annotations. Suggestions use term frequency in
the space to screen out common words. No embeddings are generated and no
search terms go to a search service.

A new device can fetch just the index blocks needed for a query and load
matching fields for the top 30 pages or 5 suggestions. Browsing also reads
the link graph for connections. Previously fetched blocks can be reused
offline. A query that needs missing blocks requires access to the remote.

Trails checks up to 16 intervening single-parent commits so that joining a
space can preserve an existing index. An unaccounted edit, merge, longer
gap or missing publication makes search fall back to a local index in IndexedDB.
The first edit of a format 2 projection rebuilds it in format 3.
That fallback can read all pages and notes. The next connected save can
publish a fresh index. Local-only spaces always use the local index.

## Account access

Trails has its own device key. Chrome opens Tonk’s regular device approval page
and returns the answer through its extension-specific HTTPS redirect. Tonk’s
worker checks the one-time request, signature and intended device, then syncs
the account directory. A space downloads on first use. Spaces created or
joined while signed out are carried into the account on sign-in.
**Sign out of Trails** leaves the account and stops automatic indexing.
It does not erase the local database or sign you out of the website.

Saved data includes the URL (including query string), title, up to 30,000
characters of page text, up to 100 links and any annotation. Choose sites
carefully. Other members of a connected space can see saved content.

Trails confirms saves locally, then syncs connected spaces in the background.
Opening a space or coming back online with the panel open also starts a sync.
While Chrome runs, Trails checks the selected space about once a minute,
even with the panel closed. It checks the account and other mounted spaces
about every five minutes. Chrome can delay these checks while asleep.

The dot beside **Saved pages** pulses during sync and stays solid when
synced. **Offline**, **paused** and **sync pending** mean remote changes
may still be outstanding. Click the indicator to retry immediately.
Incoming changes refresh open results without clearing your annotation.
Local spaces have no remote. Uninstalling clears local storage.

## Updating the unpacked extension

After rebuilding, close the side panel, click **Reload** on Tonk Trails in
`chrome://extensions` and reopen Trails. Reloading preserves IndexedDB.
Removing the extension deletes it.

The build checks that the generated JavaScript can instantiate the WASM
before switching the runtime entry point. Each build has a content-addressed
directory containing its bindings, snippets and binary. The previous build
stays available to workers that started before the switch.

## Tests

Install Playwright Core and its Chromium browser in your test environment.
Run from the workspace root after building the extension.

```sh
node browser/test.cjs
node --experimental-default-type=module browser/reload.test.cjs
cargo build --locked -p tonk-access-service --features helpers --bin tonk-access-local
cargo build --locked -p tonk-identity --example trails-test-account
node browser/sync.test.cjs
```

The panel test checks two sites with the shipped permissions, light and dark
colors, read-only previews, persistence and a simulated remote failure. The sync test targets a loopback test service with three temporary
profiles. A loopback approval page stands in for the production passkey prompt.
The test uses Chrome’s identity redirect and signed grants to check denial,
wrong-device rejection, account space discovery, reading a page and sign-out.
Neither test uses an existing browser profile or personal space.
