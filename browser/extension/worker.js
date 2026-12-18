import {preview} from "./previews.js"
import {database} from "./database.js"
import {capture, pattern} from "./trails.js"

chrome.sidePanel.setPanelBehavior({openPanelOnActionClick: false})
chrome.action.onClicked.addListener(tab => {
  chrome.sidePanel.open({windowId: tab.windowId})
  chrome.runtime.sendMessage({refreshTab: tab.id}).catch(() => {})
})
chrome.runtime.onMessage.addListener((message, sender, reply) => {
  if (message === "selectionPreview" && sender.tab?.active && !sender.tab.incognito && sender.frameId === 0) {
    inspect(sender.tab, {selectionDocument:sender.documentId}).then(() => reply(true), () => reply(false))
    return true
  }
  if (!message?.trails || sender.url !== chrome.runtime.getURL("panel.html")) return
  database(message.trails).then(data => reply({data}), error => reply({error: error.message}))
  return true
})
async function ensureSyncAlarm() {
  if ((await chrome.alarms.get("sync"))?.periodInMinutes !== 1) {
    await chrome.alarms.create("sync", {periodInMinutes: 1})
  }
}
async function sweep() {
  const {space} = await chrome.storage.local.get("space")
  const {lastSweep = 0} = await chrome.storage.session.get("lastSweep")
  const full = Date.now() - lastSweep >= 5 * 60000
  if (full) {
    await database({action:"refreshAccount"}).catch(() => {})
    await chrome.storage.session.set({lastSweep:Date.now()})
  }
  if (!full && !space) return
  for (const row of await database({action:"list"})) {
    if (!row.local && (row.name === space || (full && row.mounted))) {
      await database({action:"sync", space:row.name, subject:row.subject})
    }
  }
}
let sweeping
function backgroundSync() {
  sweeping ??= sweep().catch(() => console.warn("Trails will retry sync later."))
    .finally(() => { sweeping = undefined })
}
chrome.runtime.onInstalled.addListener(ensureSyncAlarm)
chrome.runtime.onStartup.addListener(() => { ensureSyncAlarm(); backgroundSync() })
chrome.alarms.onAlarm.addListener(alarm => {
  if (alarm.name === "sync") backgroundSync()
})
chrome.storage.local.setAccessLevel?.({accessLevel: "TRUSTED_CONTEXTS"})

// Only a completed navigation with an explicit per-site destination may
// save. Switching tabs and selecting text always use read-only lookups.
async function inspect(tab, {navigation = false, selectionDocument} = {}) {
  if (tab.incognito || !/^https?:/.test(tab.url)) return
  const origin = pattern(tab.url)
  const {dialogSites, space:selected} = await chrome.storage.local.get(["dialogSites", "space"])
  const grant = navigation && dialogSites?.[origin]
  const space = grant?.space || selected
  if (!space || (!grant && !tab.active)) return

  if (!grant && !selectionDocument) {
    // An open side panel already handles navigation and tab changes.
    const panels = await chrome.runtime.getContexts({
      windowIds:[tab.windowId], documentUrls:[chrome.runtime.getURL("panel.html")]
    })
    if (panels.length) return
  }

  let snapshot
  try {
    snapshot = await capture(tab.id)
  } catch {
    // Browser-protected pages and sites with access withheld by Chrome.
    return
  }
  const {page, documentId, selection} = snapshot
  if (pattern(page.url) !== origin) return
  if (selectionDocument && (selectionDocument !== documentId || !selection.quote)) return
  if (grant) {
    const {dialogSites} = await chrome.storage.local.get("dialogSites")
    if (dialogSites?.[origin]?.subject !== grant.subject) return
  }
  const data = await database({
    action:grant ? "save" : "read", space, subject:grant ? grant.subject : space,
    page, query:selection.quote
  })
  if ((await chrome.storage.local.get("space")).space !== space) return
  await preview({tabId:tab.id, documentId, page, space, selection}, data)
  const count = data.backlinks.length + data.shared.length + data.notes.length +
    data.similar.length + data.matches.length
  await chrome.action.setBadgeText({tabId:tab.id, text:count ? String(count) : ""})
}

chrome.tabs.onUpdated.addListener((id, change, tab) => {
  if (change.status !== "complete") return
  inspect(tab, {navigation:true}).catch(() =>
    chrome.action.setBadgeText({tabId:id, text:"!"}).catch(() => {}))
})
chrome.tabs.onActivated.addListener(({tabId}) => {
  chrome.tabs.get(tabId).then(tab => {
    if (tab.status === "complete") return inspect(tab)
  }).catch(() => {})
})
