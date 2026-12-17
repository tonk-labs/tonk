const {chromium} = require("playwright-core")
const fs = require("node:fs")
const path = require("node:path")
const os = require("node:os")
const assert = require("node:assert/strict")

async function test(root) {
  const ext = path.join(root, "extension")
  fs.cpSync(path.join(__dirname, "extension"), ext, {recursive:true})
  const file = path.join(ext, "manifest.json")
  const manifest = JSON.parse(fs.readFileSync(file))
  assert(!manifest.permissions.includes("nativeMessaging"))
  assert.deepEqual(manifest.host_permissions.sort(),["http://*/*","https://*/*"])
  for (const restart of [false,true]) {
    const context = await chromium.launchPersistentContext(path.join(root, "profile"), {
      headless:true, channel:"chromium",
      args:["--disable-extensions-except=" + ext, "--load-extension=" + ext]
    })
    try {
      const worker = context.serviceWorkers()[0] || await context.waitForEvent("serviceworker")
      await worker.evaluate(() => {
        const original = self.fetch
        self.claims = []
        self.fetch = async (input, options) => {
          const url = new URL(input.url || input, location.href)
          if (url.protocol === "chrome-extension:") return original.call(self,input,options)
          self.claims.push(url.origin + url.pathname)
          const response = new Response("Forbidden", {status:403})
          Object.defineProperty(response, "url", {value:url.href})
          return response
        }
      })
      const panel = await context.newPage()
      panel.setDefaultTimeout(12000)
      panel.on("pageerror", error => console.error(error.message))
      await panel.goto(new URL("panel.html", worker.url()).href)
      for (const colorScheme of ["dark","light"]) {
        await panel.emulateMedia({colorScheme})
        const background = await panel.evaluate(() => getComputedStyle(document.documentElement).backgroundColor)
        assert.equal(background, colorScheme === "dark" ? "rgb(24, 13, 18)" : "rgb(232, 230, 228)")
      }
      assert(await panel.evaluate(async () => {
        await document.fonts.ready
        return [...document.fonts].some(face => face.family.includes("Plex") && face.status === "loaded")
      }))
      const page = await context.newPage()
      await page.route("https://example.org/**", route => route.fulfill({
        contentType:"text/html", body:'<title>Paper</title><article>Dialog storage <a href="/two">Related</a><a href="/reference">Citation</a></article>'
      }))
      await page.route("https://example.net/**", route => route.fulfill({
        contentType:"text/html", body:'<title>Another site</title><article>Dialog storage <a href="https://example.org/reference">Citation</a></article>'
      }))
      await page.goto("https://example.org/one")
      const status = panel.locator("#status")
      try {
        if (!restart) {
          await panel.fill("#create input", "reading")
          await panel.click("#create button")
          await panel.getByText("Not indexed · local only").waitFor()
          await panel.fill("textarea", "A useful note")
          await panel.click("#save")
          await panel.getByText("Saved · local only").waitFor()
        }
        await panel.getByText("A useful note", {exact:true}).waitFor()
        if (!restart) {
          await panel.click("#auto")
          await panel.getByRole("button",{name:/Stop indexing/}).waitFor()
          await panel.click("#auto")
          await panel.getByRole("button",{name:/Auto-index/}).waitFor()
        }
        const search = async query => {
          await panel.fill("#search input",query)
          await panel.click("#search button")
          await panel.locator("#saved h2").waitFor()
        }
        for (const query of ["useful note","Dialog storage","Paper","example.org"]) {
          await search(query)
          assert.equal(await panel.locator("#saved a").getAttribute("href"),"https://example.org/one")
          if (query === "useful note") assert.match(await panel.innerText("#saved"),/Note · A useful note/)
        }
        if (!restart) {
          // A legacy checkpoint lacks a format. Simulate a readable but
          // empty index at the current revision to rule out reuse.
          const key = await worker.evaluate(async () => {
            const {space} = await chrome.storage.local.get("space")
            const key = "search-v1-" + space
            const {revision} = (await chrome.storage.local.get(key))[key]
            const snapshot = JSON.stringify({root:Array(32).fill(0), fields:{}})
            await chrome.storage.local.set({[key]:{revision,snapshot}})
            return key
          })
          await search("useful note")
          assert.match(await panel.innerText("#saved"),/Note · A useful note/)
          assert.equal(await worker.evaluate(async key =>
            (await chrome.storage.local.get(key))[key].format, key), 2)
        }
        await search("nonexistentterm")
        assert.match(await panel.innerText("#saved"),/No matches/)
        await panel.click("#library")
        await panel.locator("#saved a").waitFor()
        assert.equal(await panel.locator("#saved a").getAttribute("href"), "https://example.org/one")
        await page.goto("https://example.net/other")
        await panel.getByRole("heading",{name:"Another site"}).waitFor()
        await panel.getByText("Similar pages · 1").waitFor()
        await panel.getByText("Not indexed · local only").waitFor()
        await page.goto("https://example.org/two")
        await panel.getByText("Similar pages · 1").waitFor()
        await panel.getByText("Links here · 1").waitFor()
        await panel.getByText("Shared references · 1").waitFor()
        await page.locator('a[href="/reference"] + span').waitFor()
        await page.evaluate(() => {
          getSelection().selectAllChildren(document.querySelector("article"))
          document.dispatchEvent(new MouseEvent("mouseup"))
        })
        await panel.getByText("Related to your selection · 1").waitFor()
        const bubble = page.locator("body > span")
        await bubble.waitFor()
        const selected = await page.evaluate(() => getSelection().toString())
        await bubble.click()
        assert.equal(await page.evaluate(() => getSelection().toString()),selected)
        const session = await context.newCDPSession(page)
        const {nodes} = await session.send("Accessibility.getFullAXTree")
        assert(nodes.some(node => node.role.value === "link" && node.name?.value.includes("Paper")))
        await session.send("DOM.enable")
        await session.send("CSS.enable")
        for (const colorScheme of ["dark","light"]) {
          await page.emulateMedia({colorScheme})
          const {nodes:dom} = await session.send("DOM.getFlattenedDocument",{depth:-1,pierce:true})
          const popup = dom.find(n => n.localName === "section" && n.attributes.includes("sources"))
          assert(popup)
          const {computedStyle} = await session.send("CSS.getComputedStyleForNode",{nodeId:popup.nodeId})
          const color = computedStyle.find(style => style.name === "background-color").value
          assert.equal(color, colorScheme === "dark" ? "rgb(35, 20, 28)" : "rgb(247, 246, 245)")
        }
        await session.detach()
        await page.evaluate(() => {
          getSelection().removeAllRanges()
          document.dispatchEvent(new MouseEvent("mouseup"))
        })
        await bubble.waitFor({state:"detached"})
        await panel.getByText("Similar pages · 1").waitFor()
        if (!restart) {
          const did = await panel.inputValue("#spaces")
          await panel.click("#manage")
          const seed = "1".repeat(32)
          await panel.fill("#join input", "https://tonk.network/space/" + did + "#" + seed)
          await panel.click("#join button")
          await panel.locator("#join button:enabled").waitFor({timeout:20000})
          assert(!(await status.innerText()).includes(seed))
          const claims = await worker.evaluate(() => self.claims)
          assert(claims.some(url => url.startsWith("https://tonk.network/ucan/")), JSON.stringify(claims))
          assert.match(await status.innerText(), /could not reach this space/)
        }
        if (restart) {
          // A new origin gets previews even with the panel closed and no auto-index grant.
          const space = await panel.inputValue("#spaces")
          await panel.close()
          await page.goto("https://example.net/third")
          await page.locator("article a + span").waitFor({timeout:12000})
          await page.evaluate(() => getSelection().selectAllChildren(document.querySelector("article")))
          await bubble.waitFor({timeout:12000})
          const check = await context.newPage()
          await check.goto(new URL("panel.html",worker.url()).href)
          const reply = await check.evaluate(space => chrome.runtime.sendMessage({
            trails:{action:"library",space,subject:space}
          }),space)
          assert.deepEqual(reply.data.map(p => p.url),["https://example.org/one"])
        }
        console.log(restart ? "Reopened saved pages and annotations" : "Created, indexed and rediscovered a page")
      } catch (error) {
        if (!panel.isClosed()) console.error(await panel.locator("body").innerText())
        throw error
      }
    } finally { await context.close() }
  }
}
const root = fs.mkdtempSync(path.join(os.tmpdir(), "trails-"))
test(root).catch(error => { console.error(error); process.exitCode = 1 })
  .finally(() => fs.rmSync(root, {recursive:true,force:true}))
