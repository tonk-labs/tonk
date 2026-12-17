export async function request(message) {
  const reply = await chrome.runtime.sendMessage({trails: message})
  if (reply.error) throw new Error(reply.error)
  return reply.data
}

export function pattern(url) {
  const {protocol, hostname} = new URL(url)
  return protocol + "//" + hostname + "/*"
}

// Runs in the top frame's isolated world. Never read input values or rich editors.
export function scan() {
  function clean(value) {
    let url
    try { url = new URL(value) } catch { return }
    if (!["http:", "https:"].includes(url.protocol) || url.username || url.password) return
    if (url.searchParams.has("access") || url.pathname.startsWith("/@/") ||
        (url.hash && /^\/(space|join)\//.test(url.pathname))) return
    url.hash = ""
    return url.href
  }
  const url = clean(location.href)
  if (!url || url.length > 8192 || !document.body || document.designMode === "on") return
  const root = document.querySelector("article, main, [role=main]") || document.body
  const links = new Set()
  for (const anchor of root.querySelectorAll("a[href]")) {
    const href = clean(anchor.href)
    if (href && href !== url && href.length <= 800) links.add(href)
    if (links.size === 100) break
  }
  const parts = []
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT)
  let size = 0
  while (walker.nextNode() && size < 30000) {
    const node = walker.currentNode
    const parent = node.parentElement
    if (!parent || parent.isContentEditable ||
        parent.closest("form, textarea, script, style, noscript, select, [hidden], [aria-hidden=true]") ||
        !parent.checkVisibility({visibilityProperty: true, opacityProperty: true})) continue
    const text = node.textContent.trim()
    if (text) {
      parts.push(text)
      size += text.length
    }
  }
  const body = parts.join(" ").replace(/\s+/g, " ").slice(0, 30000)
  const selection = getSelection()
  let quote = "", prefix = "", suffix = ""
  if (selection.rangeCount && !selection.isCollapsed &&
      !document.activeElement?.closest("input, textarea, [contenteditable]")) {
    const range = selection.getRangeAt(0)
    quote = selection.toString().trim().slice(0, 3000)
    if (range.startContainer.nodeType === Node.TEXT_NODE)
      prefix = range.startContainer.data.slice(0, range.startOffset).slice(-48)
    if (range.endContainer.nodeType === Node.TEXT_NODE)
      suffix = range.endContainer.data.slice(range.endOffset, range.endOffset + 48)
  }
  if (!globalThis.trailsListening) {
    globalThis.trailsListening = true
    let previous = selection.toString()
    const notify = () => {
      const next = getSelection().toString()
      if (previous === next || !chrome.runtime.id) return
      previous = next
      chrome.runtime.sendMessage("selection").then(handled => {
        if (!handled && next.trim()) return chrome.runtime.sendMessage("selectionPreview")
      }).catch(() => {})
    }
    document.addEventListener("mouseup", notify)
    let timer
    document.addEventListener("selectionchange", () => {
      clearTimeout(timer)
      timer = setTimeout(notify, 180)
    })
  }
  return {page: {url, title: document.title.slice(0, 500), links: [...links], body},
          selection: {quote, prefix, suffix}}
}

export async function capture(tabId) {
  const [frame] = await chrome.scripting.executeScript({target: {tabId}, func: scan})
  if (!frame.result) throw new Error("Open a readable web page.")
  return {...frame.result, documentId: frame.documentId}
}
