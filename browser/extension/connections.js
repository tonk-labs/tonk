const card = (p, detail = "") => ({url: p.url, title: p.title, detail: detail.slice(0, 300)})

export function connections(pages, notes, current) {
  const result = {backlinks: [], shared: [], notes: [], previews: {}, indexed: false, count: pages.length}
  const targets = new Set(current.links), counts = new Map(), shared = []
  const byPage = new Map()
  for (const note of notes) {
    if (!byPage.has(note.page)) byPage.set(note.page, [])
    byPage.get(note.page).push(note)
  }
  for (const page of pages) {
    const annotations = byPage.get(page.id) || []
    if (page.url === current.url) {
      result.notes.push(...annotations)
      result.indexed = true
      continue
    }
    const links = new Set(page.links)
    if (links.has(current.url)) result.backlinks.push(card(page, page.body))
    const common = [...links].filter(url => targets.has(url))
    if (common.length) shared.push({page, common})
    for (const url of common) counts.set(url, (counts.get(url) || 0) + 1)
  }
  const weight = url => Math.log((pages.length + 1) / (counts.get(url) + 0.5))
  const score = item => item.common.reduce((s,url) => s + weight(url), 0)
  shared.sort((a,b) => score(b) - score(a) || a.page.url.localeCompare(b.page.url))
  for (const {page, common} of shared.slice(0,30)) {
    common.sort((a,b) => weight(b) - weight(a))
    for (const url of common) (result.previews[url] ??= []).push(result.shared.length)
    result.shared.push({...card(page, common.slice(0,3).join(" · ")), excerpt: page.body.slice(0,160)})
  }
  return result
}
