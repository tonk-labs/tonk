// Serialized by executeScript. Keep space content in closed shadow trees, out
// of page text, attributes and the scanner's next snapshot.
function decorate(expected, space, previews, sources, quote, matches) {
  if (location.href.split("#")[0] !== expected) return
  const targets = new Map(Object.entries(previews))
  const selected = () => getSelection()?.toString().trim().slice(0, 3000)
  if (quote && selected() !== quote) return
  globalThis.removeTrailPreviews?.()
  if (!targets.size && !matches.length) return
  const controller = new AbortController()
  const options = {signal: controller.signal}
  const hosts = []
  let current, timer
  function close() {
    clearTimeout(timer)
    if (!current) return
    current.popup.hidePopover()
    current.button.setAttribute("aria-expanded", "false")
    current = undefined
  }
  function leave() {
    if (!current?.pinned) timer = setTimeout(close, 180)
  }
  const onSpaceChange = (changes, area) => {
    if (area === "local" && changes.space && changes.space.newValue !== space)
      globalThis.removeTrailPreviews?.()
  }
  chrome.storage.onChanged.addListener(onSpaceChange)
  globalThis.removeTrailPreviews = () => {
    chrome.storage.onChanged.removeListener(onSpaceChange)
    close()
    controller.abort()
    for (const host of hosts) host.remove()
    delete globalThis.removeTrailPreviews
  }
  document.addEventListener("pointerdown", event => {
    if (event.target !== current?.host) close()
  }, {...options, capture: true})
  document.addEventListener("keydown", event => {
    if (event.key === "Escape" && current) {
      const {button, host} = current
      if (document.activeElement === host) button.focus({preventScroll: true})
      close()
    }
  }, options)
  window.addEventListener("resize", close, options)
  window.addEventListener("scroll", close, options)

  const root = document.querySelector("article, main, [role=main]") || document.body
  for (const anchor of root.querySelectorAll("a[href]")) {
    if (typeof anchor.href !== "string" || anchor.isContentEditable ||
        anchor.closest("form, [hidden], [aria-hidden=true]") || !anchor.getClientRects().length) continue
    const ids = targets.get(anchor.href.split("#")[0])
    if (!ids?.length) continue
    mount(anchor, ids.map(id => sources[id]))
    if (hosts.length === 200) break
  }
  if (quote && matches.length) mount(null, matches)

  function mount(anchor, items) {
    const host = document.createElement("span")
    const shadow = host.attachShadow({mode: "closed"})
    const style = document.createElement("style")
    style.textContent = `
      :host {all:initial;display:inline;vertical-align:super;line-height:0}
      button, section {color-scheme:light dark}
      button {font: bold 13px/1 system-ui; color:light-dark(#38182a, #f7f6f5); background:light-dark(#e8e6e4, #23141c);
        border:0; border-radius:5px; padding:2px 4px; cursor:pointer; margin:0 2px}
      button:hover,button[aria-expanded=true] {color:light-dark(#f7f6f5,#38182a);background:light-dark(#38182a, #f7f6f5)}
      section {position:fixed; inset:auto; margin:0; padding:12px; box-sizing:border-box;
        width:min(340px, calc(100vw - 16px)); max-height:min(430px, 60vh); overflow:auto;
        border:1px solid #86757d; border-radius:12px; background:light-dark(#f7f6f5, #23141c); color:light-dark(#38182a, #f7f6f5);
        font:14px/1.5 "IBM Plex Sans",system-ui; overflow-wrap:anywhere}
      strong {font-size:14px; letter-spacing:.02em; text-transform:lowercase}
      a {display:block; padding:9px 0 2px; margin-top:8px; border-top:1px solid light-dark(#38182a47, #f7f6f547);
         color:light-dark(#38182a, #f7f6f5); font-weight:600; text-decoration:none}
      a:hover {text-decoration:underline}
      small {display:block; color:light-dark(#5b4953, #c9bec4); font-size:12px; font-weight:400}
      p {margin:3px 0 0; color:light-dark(#5b4953, #c9bec4)}
    `
    const button = document.createElement("button")
    button.type = "button"
    button.textContent = "‡" + items.length
    button.setAttribute("aria-label", "Show " + items.length + (anchor ? " saved sources for this link" : " similar pages for this selection"))
    button.setAttribute("aria-expanded", "false")
    const popup = document.createElement("section")
    popup.popover = "manual"
    popup.id = "sources"
    button.setAttribute("aria-controls", popup.id)
    shadow.append(style, button, popup)
    if (anchor) {
      anchor.after(host)
    } else {
      host.style.cssText = "all:initial;position:fixed;z-index:2147483647;line-height:1"
      document.body.append(host)
      const position = () => {
        const selection = getSelection()
        if (!selection?.rangeCount || selected() !== quote) {
          if (current?.host === host) close()
          host.remove()
          return
        }
        const range = selection.getRangeAt(0)
        const rects = range.getClientRects()
        const backward = selection.focusNode === range.startContainer && selection.focusOffset === range.startOffset
        const rect = rects[backward ? 0 : rects.length - 1] || range.getBoundingClientRect()
        const x = backward ? rect.left - host.offsetWidth - 4 : rect.right + 4
        host.style.left = Math.max(4, Math.min(x, innerWidth - host.offsetWidth - 4)) + "px"
        host.style.top = Math.max(4, rect.top - host.offsetHeight / 2) + "px"
        host.style.visibility = rect.bottom < 0 || rect.top > innerHeight ? "hidden" : "visible"
      }
      // Keep the original selection intact while opening or following a result.
      shadow.addEventListener("mousedown", event => event.preventDefault())
      document.addEventListener("selectionchange", position, options)
      window.addEventListener("scroll", position, {...options, capture:true})
      window.addEventListener("resize", position, options)
      position()
    }
    hosts.push(host)

    function show(pinned) {
      clearTimeout(timer)
      if (current?.host === host && !pinned) return
      close()
      if (!host.isConnected || location.href.split("#")[0] !== expected) return
      current = {host, button, popup, pinned}
      const title = document.createElement("strong")
      title.textContent = (anchor ? "Also linked from · " : "Similar pages · ") + items.length +
        (!pinned && items.length > 3 ? " · Click ‡ for all" : "")
      popup.replaceChildren(title)
      for (const source of items.slice(0, pinned ? items.length : 3)) {
        const url = new URL(source.url)
        if (!["http:", "https:"].includes(url.protocol)) continue
        const link = document.createElement("a")
        link.href = url.href
        link.target = "_blank"
        link.rel = "noopener noreferrer"
        link.textContent = source.title || url.hostname
        const domain = document.createElement("small")
        domain.textContent = url.hostname
        link.append(domain)
        popup.append(link)
        if (source.excerpt || source.detail) {
          const text = document.createElement("p")
          text.textContent = source.excerpt || source.detail
          popup.append(text)
        }
      }
      button.setAttribute("aria-expanded", "true")
      popup.showPopover()
      const rect = button.getBoundingClientRect()
      const left = Math.min(rect.left, innerWidth - popup.offsetWidth - 8)
      const below = rect.bottom + 5
      const top = below + popup.offsetHeight < innerHeight - 8 ? below : rect.top - popup.offsetHeight - 5
      popup.style.left = Math.max(8, left) + "px"
      popup.style.top = Math.max(8, top) + "px"
    }
    button.onpointerenter = button.onfocus = () => show(false)
    button.onclick = () => current?.host === host && current.pinned ? close() : show(true)
    popup.onpointerenter = () => clearTimeout(timer)
    button.onpointerleave = popup.onpointerleave = leave
    shadow.addEventListener("focusout", event => {
      if (!event.relatedTarget && current?.host === host && !current.pinned) leave()
    })
  }
}

export async function preview(target, data) {
  await chrome.scripting.executeScript({
    target: {documentIds: [target.documentId], tabId: target.tabId},
    func: decorate, args: [target.page.url, target.space, data.previews, data.shared,
      target.selection?.quote || "", data.matches || []]
  })
}
