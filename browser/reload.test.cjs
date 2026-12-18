// Rebuild after Chrome has loaded the bindings but before the first WASM fetch.
const {chromium} = require("playwright-core")
const fs = require("node:fs")
const path = require("node:path")
const os = require("node:os")
const assert = require("node:assert/strict")

async function test(root) {
  const {publishRuntime} = await import("./publish-runtime.mjs")
  const ext = path.join(root, "extension")
  const out = path.join(ext, "runtime")
  fs.cpSync(path.join(__dirname, "extension"), ext, {recursive:true})
  // Test-only worker hooks let us delay first use until after publishing.
  fs.appendFileSync(path.join(ext, "worker.js"), '\nimport {build} from "./runtime/index.js"\nObject.assign(self, {build, database})\nchrome.runtime.onMessage.addListener((m,s,reply) => { if (m === "build") reply(build) })\n')
  const context = await chromium.launchPersistentContext("", {headless:true,channel:"chromium",
    args:["--enable-unsafe-extension-debugging"], ignoreDefaultArgs:["--disable-extensions"]})
  try {
    // Install as unpacked, like the developer-mode UI. Command-line-only
    // extensions are disabled by Chrome when they request a runtime reload.
    const cdp = await context.browser().newBrowserCDPSession()
    const manager = await context.newPage()
    await manager.goto("chrome://extensions/")
    await manager.locator("#devMode").click({timeout:5000})
    await cdp.send("Extensions.loadUnpacked", {path:ext})
    const worker = context.serviceWorkers()[0] || await context.waitForEvent("serviceworker")
    const first = await worker.evaluate(() => self.build)
    const stage = path.join(root, "stage")
    fs.cpSync(path.join(out, first), stage, {recursive:true})
    // Give one function a new import name of the same byte length.
    const wasm = path.join(stage, "worker_bg.wasm")
    const js = path.join(stage, "worker.js")
    const bindings = fs.readFileSync(js, "utf8")
    const bytes = fs.readFileSync(wasm)
    const module = await WebAssembly.compile(bytes)
    const {name} = WebAssembly.Module.imports(module).find(i => i.name.startsWith("__wbg_get_with_ref_key_"))
    const changed = name.replace("__wbg_", "__alt_")
    const offset = bytes.indexOf(name)
    assert(offset >= 0)
    bytes.write(changed, offset, "ascii")
    fs.writeFileSync(wasm, bytes)
    await assert.rejects(publishRuntime(stage, out), WebAssembly.LinkError)
    assert(fs.readFileSync(path.join(out, "index.js"), "utf8").includes(first))
    // A fresh staging directory mirrors the next build, with matching glue.
    const next = path.join(root, "next")
    fs.renameSync(stage, next)
    fs.writeFileSync(path.join(next, "worker.js"), bindings.replaceAll(name, changed))
    const second = await publishRuntime(next, out)
    assert.notEqual(first, second)
    const space = await worker.evaluate(() => self.database({action:"create",space:"before-reload"}))
    // Playwright may reuse its worker handle across an MV3 restart. Verify
    // the running generation from a newly opened panel after the old one closes.
    const url = new URL("panel.html",worker.url()).href
    const panel = await context.newPage()
    await panel.goto(url)
    const closed = panel.waitForEvent("close", {timeout:10000})
    await manager.bringToFront()
    await manager.locator("extensions-item").filter({hasText:"Tonk Trails"}).locator("#dev-reload-button").click({timeout:5000})
    await closed
    const fresh = await context.newPage()
    // Chrome temporarily blocks extension URLs between unload and registration.
    const deadline = Date.now() + 10000
    for (;;) {
      try { await fresh.goto(url); break }
      catch (error) {
        if (!error.message.includes("ERR_BLOCKED_BY_CLIENT") || Date.now() > deadline) throw error
        await new Promise(resolve => setTimeout(resolve, 100))
      }
    }
    assert.equal(await fresh.evaluate(() => chrome.runtime.sendMessage("build")), second)
    const {data:spaces} = await fresh.evaluate(() => chrome.runtime.sendMessage({trails:{action:"list"}}))
    assert.equal(spaces[0].name, space)
    console.log("Rejected mixed imports, loaded both generations and preserved Dialog data across reload")
  } catch (error) {
    const manager = context.pages().find(page => page.url().startsWith("chrome://extensions"))
    if (manager) console.error(await manager.locator("body").ariaSnapshot().catch(() => ""))
    throw error
  } finally { await context.close() }
}
const root = fs.mkdtempSync(path.join(os.tmpdir(), "trails-reload-"))
test(root).catch(error => { console.error(error); process.exitCode = 1 })
  .finally(() => fs.rmSync(root, {recursive:true,force:true}))
