import init, {activate, build, searchPassages} from "./runtime/index.js"
import {connections} from "./connections.js"

const schema = {
  "trail-page": {url: "text", title: "text", body: "text", links: "text"},
  "trail-note": {page: "entity", quote: "text", comment: "text", prefix: "text", suffix: "text"}
}

let runtime
async function boot() {
  try {
    await init()
  } catch (error) {
    console.error("Trails runtime failed to load", build, error)
    throw Error("Trails could not load its runtime. Reload Tonk Trails at chrome://extensions, then reopen the panel.")
  }
  return activate("trails-" + build, [])
}

function service() {
  runtime ??= boot().catch(error => { runtime = undefined; throw error })
  return runtime
}

// Dispatch directly to Tonk's in-process Axum router. The origin supplies the
// deployment context. No HTTP fetch of these synthetic API requests occurs.
async function api(path, method = "GET", body) {
  const worker = await service()
  const json = typeof body === "object"
  const request = new Request("https://tonk.network/api/" + path, {
    method, body: json ? JSON.stringify(body) : body,
    headers: {"Content-Type": json ? "application/json" : "text/plain"}
  })
  const event = new FetchEvent("fetch", {request})
  const response = await worker.onfetch(event)
  const text = await response.text()
  if (!response.ok) {
    let detail
    try { detail = JSON.parse(text).error } catch {}
    throw Error(detail?.message || text || "Tonk returned " + response.status)
  }
  return text ? JSON.parse(text) : null
}

async function account() {
  const {status, rootDid, accountState} = await api("account")
  return status === "registered" ? {rootDid, accountState} : null
}

async function login() {
  if (await account()) throw Error("Already signed in. Reopen Trails to refresh.")
  const worker = await service()
  const approval = new URL(await worker.startSignIn("https://tonk.network", chrome.identity.getRedirectURL()))
  approval.searchParams.set("name", "Tonk Trails")
  const callback = approval.searchParams.get("callback")
  let answer
  try {
    answer = await chrome.identity.launchWebAuthFlow({url: approval.href, interactive: true})
  } catch {
    throw Error("Sign-in closed or unavailable. Try again from Spaces.")
  }
  if (!answer || answer.split("#")[0] !== callback) throw Error("Unexpected sign-in response.")
  const denied = new URLSearchParams(new URL(answer).hash.slice(1)).has("deny")
  try {
    await worker.finishSignIn(answer)
  } catch {
    // The returned URL contains the device grant. Never forward it or raw errors.
    throw Error(denied ? "Sign-in declined." : "Could not verify or attach the account. Try signing in again.")
  }
  return account()
}

async function catalog() {
  const worker = await service()
  const rows = await worker.directorySpaces()
  const mounted = new Set(((await api("profile")).space || []).map(row => row.key))
  return rows.filter(row => row.synced || mounted.has(row.key)).map(({key,name,synced}) =>
    ({name:key, subject:key, label:name || key.slice(-8), local:!synced, mounted:mounted.has(key)}))
}

function definition(concept) {
  let doc = "", fields = ""
  for (const [key, kind] of Object.entries(schema[concept])) {
    doc += "attribute!: &" + concept + "-" + key + "\n  description: \"Trails " + key +
      "\"\n  the: xyz.tonk." + concept + "/" + key + "\n  as: " + kind + "\n\n"
    fields += "    " + key + ": " + concept + "-" + key + "\n"
  }
  return doc + "concept!: &" + concept + "\n  description: \"Trails\"\n  with:\n" + fields
}

function entity(value) {
  if (!/^(did:key:[a-zA-Z0-9]+|urn:uuid:[a-f0-9-]{36})$/.test(value)) throw Error("Invalid Trails reference")
  return value
}

function assertion(concept, id, values) {
  let doc = concept + "!:\n  this: " + entity(id) + "\n"
  for (const [key, type] of Object.entries(schema[concept])) {
    const value = values[key]
    if (typeof value !== "string") throw Error("Missing " + key)
    doc += "  " + key + ": " + (type === "entity" ? entity(value) : JSON.stringify(value)) + "\n"
  }
  return doc
}

async function read(base, concept, source, fields = Object.keys(schema[concept]), filter = {}) {
  const query = concept + ":\n  this: " + (filter.id ? entity(filter.id) : "?id") + "\n" +
    fields.map(k => "  " + k + ": " + (filter[k] ? entity(filter[k]) : "?" + k)).join("\n")
  try {
    const result = await api(base + "/evaluate?transact=false", "POST", query)
    if (source) {
      const tree = result.revision_after?.tree
      if (source.tree && JSON.stringify(source.tree) !== JSON.stringify(tree)) source.changed = true
      source.tree = tree
    }
    return result.matches_after[0].results.map(row => ({...row.fields, id: row.this, ...filter}))
  } catch (error) {
    if (/unknown concept|not found on the branch/i.test(error.message)) return null
    throw error
  }
}

function pageRows(rows) {
  return (rows || []).filter(row => /^https?:\/\//i.test(row.url)).map(row => {
    let links
    try { links = JSON.parse(row.links) } catch {}
    return {...row, links: Array.isArray(links) ? links.filter(s => /^https?:\/\//i.test(s)) : []}
  })
}

// Chrome keeps one opaque checkpoint per space. Dialog owns the index blocks.
// A new branch revision requires reconciling the resolved pages and notes.
async function search(space, base, revision, query, exclude, context) {
  // A miss (undefined) permits a local rebuild. An empty list is a
  // definitive answer from the shared index and needs no document scan.
  if (revision) {
    try {
      const hits = await (await service()).sharedSearch(space, query, exclude, context)
      if (hits !== undefined) return hits
    } catch {
      console.warn("Shared Trails search unavailable, using the local index.")
    }
  }
  const key = "search-v1-" + space
  // Keep the storage key stable so a successful rebuild replaces the old
  // checkpoint even when the space revision hasn't changed.
  const format = 2
  const cached = (await chrome.storage.local.get(key))[key]
  const saved = cached?.format === format ? cached : undefined
  const version = revision && JSON.stringify(revision)
  const current = version && saved?.revision === version && saved.snapshot
  let pages, notes
  async function run(snapshot, reuse) {
    if (!reuse) {
      pages ??= pageRows(await read(base, "trail-page"))
      notes ??= await read(base, "trail-note") || []
    }
    const [checkpoint, hits] = await searchPassages(space, reuse ? undefined : pages,
      reuse ? undefined : notes, snapshot, query, exclude, context)
    if (checkpoint) await chrome.storage.local.set({[key]:{format, revision:version, snapshot:checkpoint}})
    return hits
  }
  try {
    return await run(saved?.snapshot, current)
  } catch (error) {
    if (!saved) throw error
    // Missing local blocks or an obsolete checkpoint can be rebuilt from Dialog.
    return run(undefined, false)
  }
}

async function trackedSync(message) {
  const key = "sync:" + message.space
  const report = state => chrome.storage.session.set({[key]:{state, at:Date.now()}})
  await report("syncing")
  let state
  try {
    state = await dispatch(message)
  } catch {
    state = navigator.onLine ? "sync pending" : "offline"
  }
  await report(state)
  return state
}

async function dispatch({action, invite, space, subject, page, note, query, publication}) {
  if (action === "account") return account()
  if (action === "refreshAccount") {
    if (await account()) await (await service()).syncAccount()
    return account()
  }
  if (action === "login" || action === "logout") {
    let result
    if (action === "login") {
      result = await login()
    } else {
      await chrome.storage.local.remove(["dialogSites", "space"])
      await api("account", "DELETE")
      result = await account()
    }
    // Refresh all windows even if the initiating panel closed during approval.
    await chrome.storage.local.set({accountChange:crypto.randomUUID()})
    return result
  }
  if (action === "list") return catalog()
  if (action === "create") {
    if (!space || space.length > 100 || /[\/?#]/.test(space)) throw Error("Choose a short space name.")
    return (await api("repository/" + encodeURIComponent(space), "PUT", {branch: {main: {}}})).name
  }
  if (action === "join") {
    if (!invite.startsWith("https://tonk.network/")) throw Error("Paste a passlink from tonk.network.")
    try {
      return (await api("profile/join", "POST", {url: invite})).repository.name
    } catch (error) {
      // Never forward a response that might include the secret fragment.
      const messages = [
        "This passlink is invalid.",
        "This invite was issued to a different identity.",
        "This invite has been revoked.",
        "This passlink expired. Ask for a new one.",
        "Tonk could not reach this space. Try again.",
        "This space's host declined the invite. Its owner needs to check the space's plan.",
        "This space is private. Ask someone in it for a passlink."
      ]
      throw Error(messages.find(message => error.message.includes(message)) ||
        "Tonk could not join this space. Check that you copied the complete passlink.")
    }
  }
  const selected = (await catalog()).find(row => row.name === space && row.subject === subject)
  if (!selected) throw Error("Choose a space in Trails.")
  // A listed space may have no replica on this device until first use.
  const repo = await api("repository/" + space)
  const base = "repository/" + space + "/branch/main"
  if (action === "sync") {
    if (selected.local) return "local only"
    const sync = () => api(base + "/sync", "POST")
    async function rebuild() {
      const snapshot = {}
      const pages = pageRows(await read(base, "trail-page", snapshot))
      const notes = await read(base, "trail-note", snapshot) || []
      if (!snapshot.tree || snapshot.changed) return false
      await (await service()).publishSearch(space, snapshot.tree, pages, notes)
      return true
    }
    const head = async () => JSON.stringify((await api("repository/" + space)).branch?.main?.revision?.tree)
    let published = publication?.published
    if (publication && !published) {
      try {
        if (await rebuild()) published = await head()
      } catch {
        // Source records must still sync if publication loses a race.
        console.warn("Trails could not publish search for this revision.")
      }
    }
    let result = await sync()
    if (publication && result.success && result.disposition === "completed") {
      // A pull can merge concurrent changes. Never combine either parent's
      // postings. Retry once using the newly resolved records.
      let retry = false
      try {
        if (!published || await head() !== published) {
          retry = await rebuild()
        }
      } catch {
        console.warn("Trails could not refresh search after sync.")
      }
      if (retry) result = await sync()
    }
    if (result.success && result.disposition === "completed") return "synced"
    return ["paused", "offline"].includes(result.disposition) ? result.disposition : "sync pending"
  }
  let revision = repo.branch?.main?.revision
  if (action === "search") return search(space, base, revision, query)
  // Navigation needs the link graph. Keep unrelated bodies and notes remote.
  const fields = action === "library" ? ["url","title"] : ["url","title","links"]
  const stored = await read(base, "trail-page", undefined, fields)
  const pages = pageRows(stored)
  if (action === "library") return pages.map(({url,title}) => ({url,title}))
  if (!["read","save"].includes(action) || !/^https?:\/\//.test(page.url)) throw Error("Open a web page first.")
  const current = pages.find(p => p.url === page.url)
  const targets = new Set(page.links)
  for (const other of pages) {
    other.body = ""
    if (other !== current && other.links.some(link => link === page.url || targets.has(link))) {
      const rows = await read(base, "trail-page", undefined, ["body"], {id:other.id})
      other.body = rows?.[0]?.body || ""
    }
  }
  const id = current?.id || "urn:uuid:" + crypto.randomUUID()
  const annotations = current || note ? await read(base, "trail-note", undefined, undefined, {page:id}) : []
  let notes = annotations || []
  let state = selected.local ? "local only" : "connected"
  if (action === "save") {
    const previous = current && pageRows(await read(base, "trail-page", undefined, undefined, {id}))[0]
    const docs = []
    if (!stored) docs.push(definition("trail-page"))
    if (note && !annotations) docs.push(definition("trail-note"))
    if (!previous || previous.title !== page.title || previous.body !== page.body ||
        JSON.stringify(previous.links) !== JSON.stringify(page.links)) {
      docs.push(assertion("trail-page", id, {...page, links: JSON.stringify(page.links)}))
    }
    const noteId = note && "urn:uuid:" + crypto.randomUUID()
    if (note) docs.push(assertion("trail-note", noteId, {...note, page: id}))
    if (docs.length) await api(base + "/evaluate?transact=true", "POST", docs.join("\n"))
    const snapshot = {}
    const saved = pageRows(await read(base, "trail-page", snapshot, undefined, {id}))
    if (saved.length !== 1 || saved[0].url !== page.url) throw Error("Could not verify the saved page.")
    if (current) Object.assign(current, saved[0])
    else pages.push(saved[0])
    if (note) notes = await read(base, "trail-note", snapshot, undefined, {page:id}) || []
    revision = null
    if (!selected.local) {
      const added = note ? notes.find(n => n.id === noteId) : undefined
      let published
      if (snapshot.tree && !snapshot.changed && (!note || added)) {
        try {
          const patch = {tree:snapshot.tree, previous, page:saved[0], note:added}
          if (await (await service()).patchSearch(space, patch)) {
            revision = (await api("repository/" + space)).branch?.main?.revision
            published = JSON.stringify(revision?.tree)
          }
        } catch {
          // The save already committed. Recover from resolved records during sync.
          console.warn("Trails will rebuild search during sync.")
        }
      }
      state = "saved locally"
      database({action:"sync", space, subject, publication:{published}}).catch(() => {})
    }
  }
  const selection = query?.trim()
  const context = !selection && page.body ? [page.title || "", page.body] : undefined
  const data = {...connections(pages, notes, page), matches:[], similar:[], state}
  if ((selection || context) && pages.some(other => other.url !== page.url)) {
    // A failed derived search must not hide a confirmed save or backlinks.
    try {
      data[selection ? "matches" : "similar"] = await search(space, base,
        revision, selection || "", page.url, context)
    } catch {
      data.searchError = "Could not load similar pages."
    }
  }
  return data
}

// Serialize read-modify-write operations, including across windows and auto-indexing.
let queue = Promise.resolve()
export function database(message) {
  const result = queue.then(() => message.action === "sync" ? trackedSync(message) : dispatch(message))
  queue = result.catch(() => {})
  return result
}
