import {preview} from "./previews.js"
import {capture, pattern, request} from "./trails.js"

const $ = selector => document.querySelector(selector)
const spaces = $("#spaces"), setup = $("#setup"), status = $("#status")
const comment = $("textarea"), results = $("#results")
const windowId = (await chrome.windows.getCurrent()).id
let active, version = 0, catalog = []
const drafts = new Map()

function render(data) {
  active.indexed = data.indexed
  label()
  $("#library").textContent = "Saved pages · " + data.count
  status.textContent = (data.indexed ? "Indexed" : "Not indexed") + (data.state === "local only" ? " · local only" : "")
  preview(active, data).catch(() => {})
  results.replaceChildren()
  for (const [key, title] of Object.entries({
    notes: "On this page", matches: "Related to your selection", similar: "Similar pages",
    backlinks: "Links here", shared: "Shared references"
  })) {
    const items = data[key]
    if (!items.length) continue
    const heading = document.createElement("h2")
    heading.textContent = title + " · " + items.length
    results.append(heading)
    for (const item of items) {
      const row = document.createElement("article")
      const link = document.createElement("a")
      const detail = document.createElement("div")
      if (key === "notes") {
        if (item.quote) {
          const encode = text => encodeURIComponent(text).replaceAll("-", "%2D")
          const {prefix, quote, suffix} = item
          link.href = active.page.url + "#:~:text=" + (prefix ? encode(prefix) + "-," : "") +
            encode(quote) + (suffix ? ",-" + encode(suffix) : "")
          link.textContent = "“" + quote + "”"
        }
        detail.textContent = item.comment
      } else {
        link.href = item.url
        link.textContent = item.title || item.url
        detail.textContent = item.detail
      }
      link.target = "_blank"
      link.rel = "noopener"
      row.append(link, detail)
      results.append(row)
    }
  }
  if (data.searchError) results.append(data.searchError)
  else if (!results.childElementCount) results.textContent = "No connections yet in this space."
}

function label() {
  $("#save").textContent = comment.value.trim() || active?.selection.quote ? "Save annotation" : active?.indexed ? "Update page" : "Index page"
}
comment.oninput = label

async function refresh() {
  const id = ++version
  if (active) {
    if (active.space !== spaces.value) preview(active, {previews: {}, shared: []}).catch(() => {})
    if (comment.value) drafts.set(active.key, comment.value)
    else drafts.delete(active.key)
  }
  active = null
  $("main").hidden = true
  const row = catalog.find(row => row.name === spaces.value)
  clearSearch()
  $("#library").textContent = "Saved pages"
  if (!spaces.value) { results.replaceChildren(); return }
  const [tab] = await chrome.tabs.query({active: true, windowId})
  let snapshot
  try {
    if (!tab || tab.incognito) throw Error()
    snapshot = await capture(tab.id)
  } catch {
    if (id === version) status.textContent = tab?.incognito
      ? "Trails is paused in private tabs."
      : "Trails can’t read this tab. You can still search saved pages."
    return
  }
  const {dialogSites: sites = {}} = await chrome.storage.local.get("dialogSites")
  if (id !== version) return
  const {page, selection} = snapshot
  const origin = pattern(page.url)
  const key = JSON.stringify([spaces.value, tab.id, page.url])
  active = {...snapshot, key, tabId: tab.id, space: spaces.value,
    subject: catalog.find(row => row.name === spaces.value).subject, origin, auto: sites[origin]}
  comment.value = drafts.get(key) || ""
  $("#host").textContent = new URL(page.url).hostname
  $("h1").textContent = page.title || page.url
  $("blockquote").textContent = selection.quote
  $("blockquote").hidden = !selection.quote
  $("#auto").textContent = active.auto ? "Stop indexing this site into " + (catalog.find(r => r.subject === active.auto.subject)?.label || "previous space") :
    "Auto-index " + new URL(page.url).hostname + " into " + row.label
  label()
  results.replaceChildren()
  $("main").hidden = false
  status.textContent = "Checking this page…"
  try {
    const data = await request({action: "read", space: active.space, subject: active.subject,
      page, query: selection.quote})
    if (id === version) render(data)
  } catch (error) {
    if (id === version) status.textContent = error.message
  }
}

async function load(preferred) {
  const account = await request({action:"account"})
  $("#login").hidden = !!account
  $("#logout").hidden = !account
  $("#refreshAccount").hidden = !account
  $("#identity").textContent = account
    ? "Signed in · " + account.rootDid.slice(-12) + (account.accountState === "ready" ? "" : " · Account sync pending")
    : "Approve Trails as a device to open your account spaces. Spaces already in Trails will join your account."
  $("#local-info").textContent = account
    ? "Check the space selector for sync status after creation."
    : "Local spaces stay in this browser until you sign in. Removing the extension deletes local data."
  catalog = await request({action: "list"})
  spaces.replaceChildren(...catalog.map(row =>
    new Option(row.label + " · " + (row.local ? "local" : "connected"), row.name)))
  if (catalog.some(row => row.name === preferred)) spaces.value = preferred
  else if (account && catalog.length) {
    spaces.prepend(new Option("Choose a space…", "", true, true))
    spaces.options[0].disabled = true
  }
  spaces.hidden = !catalog.length
  setup.hidden = !!catalog.length
  $("nav").hidden = !spaces.value
  if (!spaces.value && catalog.length) status.textContent = "Choose a space to start indexing."
  if (!catalog.length) status.textContent = "Connect or create a space to start indexing pages."
  await chrome.storage.local.set({space: spaces.value})
  syncSpace()
  await refresh()
}

function run(element, event, task) {
  element.addEventListener(event, async e => {
    e.preventDefault()
    const button = element.querySelector("button") || element
    button.disabled = true
    status.textContent = "Working…"
    try { await task() }
    catch (error) { status.textContent = error.message }
    finally { button.disabled = false }
  })
}

for (const action of ["login", "logout"]) {
  const button = $("#" + action)
  button.onclick = async () => {
    button.disabled = true
    $("#auth").textContent = action === "login" ? "Approve Trails in the Tonk window…" : "Signing out…"
    try {
      await request({action})
      $("#auth").textContent = ""
    } catch (error) {
      $("#auth").textContent = error.message
    } finally {
      button.disabled = false
    }
  }
}

chrome.storage.onChanged.addListener((changes, area) => {
  if (area !== "local" || !changes.accountChange) return
  drafts.clear()
  comment.value = ""
  $("#saved").replaceChildren()
  spaces.replaceChildren()
  catalog = []
  $("nav").hidden = true
  status.textContent = "Opening spaces…"
  refresh()
  load().catch(error => { status.textContent = error.message })
})

run($("#refreshAccount"), "click", async () => {
  await request({action:"refreshAccount"})
  await load(spaces.value)
})

$("#manage").onclick = () => { setup.hidden = !setup.hidden }
spaces.onchange = async () => {
  $("nav").hidden = !spaces.value
  await chrome.storage.local.set({space: spaces.value})
  syncSpace()
  await refresh()
}
for (const action of ["create", "join"]) {
  const element = $("#" + action)
  run(element, "submit", async () => {
    const input = element.querySelector("input")
    const value = input.value.trim()
    input.value = ""
    const joining = action === "join"
    status.textContent = joining ? "Joining the space…" : "Creating space…"
    const selected = await request(joining ? {action, invite:value} : {action, space:value})
    await load(selected)
    if (spaces.value !== selected) {
      setup.hidden = false
      throw Error("Could not open this space.")
    }
  })
}

function destination() {
  const {name:space, subject} = catalog.find(row => row.name === spaces.value)
  return {space, subject}
}

const sync = $("#sync")
function indicate(state) {
  sync.dataset.state = state
  sync.disabled = state === "syncing"
  sync.querySelector("span").textContent = sync.disabled ? "syncing…" : state
}

function syncSpace() {
  const row = catalog.find(row => row.name === spaces.value)
  sync.hidden = !row || row.local
  if (sync.hidden) return
  indicate("syncing")
  request({action:"sync", ...destination()}).catch(() => {
    if (spaces.value === row.name) indicate("sync pending")
  })
}
sync.onclick = syncSpace
window.addEventListener("online", syncSpace)
chrome.storage.onChanged.addListener((changes, area) => {
  if (area !== "session" || sync.hidden) return
  const update = changes["sync:" + spaces.value]?.newValue
  if (!update) return
  indicate(update.state)
  if (update.state !== "synced") return
  // Keep the current draft, selection and search intact during a pull.
  if (!saved.hidden) showPages(input.value.trim(), true)
  const target = active
  if (!target || target.space !== spaces.value) return
  request({action:"read", space:target.space, subject:target.subject,
    page:target.page, query:target.selection.quote}).then(data => {
    if (active === target) render(data)
  }).catch(() => {})
})
let searchVersion = 0
const input = $("#search input"), saved = $("#saved")
function clearSearch() {
  ++searchVersion
  saved.hidden = true
  saved.replaceChildren()
  input.value = ""
}

async function showPages(query, background = false) {
  const space = destination()
  const id = ++searchVersion
  saved.hidden = false
  if (!background) {
    saved.textContent = query ? "Searching…" : "Loading pages…"
    status.textContent = ""
  }
  let pages
  try {
    pages = await request({action:query ? "search" : "library", ...space, query})
  } catch (error) {
    if (id === searchVersion) saved.textContent = error.message
    return
  }
  if (id !== searchVersion || space.space !== spaces.value) return
  saved.replaceChildren()
  const heading = document.createElement("h2")
  heading.textContent = (query ? "Search results" : "Saved pages") + " · " + pages.length
  saved.append(heading)
  for (const {url,title,detail,kind} of pages) {
    const row = document.createElement("article")
    const link = document.createElement("a")
    link.href = url
    link.textContent = title || url
    link.target = "_blank"
    link.rel = "noopener"
    row.append(link)
    if (detail && detail !== link.textContent) {
      const excerpt = document.createElement("div")
      excerpt.textContent = (kind === "comment" ? "Note · " : kind === "quote" ? "Quote · " : "") + detail
      row.append(excerpt)
    }
    saved.append(row)
  }
  if (!pages.length) saved.append(query ? "No matches in this space." : "No pages indexed yet.")
}

run($("#search"), "submit", () => showPages(input.value.trim()))
input.oninput = () => {
  ++searchVersion
  saved.hidden = true
  saved.replaceChildren()
}
run($("#library"), "click", () => {
  if (!saved.hidden && !input.value) return clearSearch()
  clearSearch()
  return showPages("")
})

async function save(target, annotate) {
  const {page, selection, space, tabId} = target
  const latest = await capture(tabId)
  if (latest.page.url !== page.url || target !== active) throw Error("Page changed. Check the selection.")
  const text = comment.value
  const note = annotate && (selection.quote || text.trim()) ? {...selection, comment: text} : null
  const data = await request({action: "save", space, subject: target.subject, page: latest.page, note, query: selection.quote})
  if (target !== active) return
  if (note && comment.value === text) {
    comment.value = ""
    drafts.delete(target.key)
  }
  label()
  render(data)
  status.textContent = data.state === "local only" ? "Saved · local only" : "Saved locally"
}
run($("#save"), "click", () => save(active, true))
run($("#auto"), "click", async () => {
  const target = active
  const {dialogSites: sites = {}} = await chrome.storage.local.get("dialogSites")
  if (target.auto) {
    delete sites[target.origin]
  } else {
    await save(target, false)
    sites[target.origin] = {space: target.space, subject: target.subject}
  }
  await chrome.storage.local.set({dialogSites: sites})
  await refresh()
})

chrome.tabs.onActivated.addListener(info => { if (info.windowId === windowId) refresh() })
chrome.tabs.onUpdated.addListener((id, change, tab) => {
  if (tab.active && tab.windowId === windowId && (change.url || change.status === "complete")) refresh()
})
chrome.runtime.onMessage.addListener((message, sender, reply) => {
  if (message?.refreshTab) refresh()
  if (message === "selection" && sender.tab?.active && sender.tab.windowId === windowId) {
    reply(true)
    refresh()
  }
})
load((await chrome.storage.local.get("space")).space).catch(error => {
  status.textContent = error.message
})
