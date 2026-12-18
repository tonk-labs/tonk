// Integration with the workspace's ephemeral access service, no production credentials.
const {chromium} = require("playwright-core")
const fs = require("node:fs")
const path = require("node:path")
const os = require("node:os")
const assert = require("node:assert/strict")
const {spawn,execFileSync} = require("node:child_process")
const {once} = require("node:events")

async function test() {
  const ext = fs.mkdtempSync(path.join(os.tmpdir(), "trails-sync-"))
  const server = spawn(path.resolve("target/debug/tonk-access-local"), [], {stdio:["ignore","pipe","inherit"]})
  const profiles = []
  // Stand in for the passkey page only. Chrome handles the real redirect,
  // and Tonk verifies the actual signed grant against the requesting profile.
  let delivery, audience
  const approval = require("node:http").createServer((req,res) => {
    const url = new URL(req.url,"http://localhost")
    audience = url.searchParams.get("audience")
    const callback = url.searchParams.get("callback")
    if (!callback) return res.writeHead(404).end()
    const fragment = new URLSearchParams(delivery ? {
      authorize:Buffer.from(JSON.stringify(delivery)).toString("base64")
    } : {deny:"cancelled"})
    res.writeHead(302,{location:callback + "#" + fragment}).end()
  })
  approval.listen(0,"127.0.0.1")
  await once(approval,"listening")
  try {
    const [line] = await once(server.stdout,"data")
    const origin = new URL(line.toString().match(/ACCESS_SERVICE_URL=(\S+)/)[1]).origin
    assert(["localhost","127.0.0.1"].includes(new URL(origin).hostname))
    fs.cpSync(path.join(__dirname,"extension"), ext, {recursive:true})
    const manifest = path.join(ext,"manifest.json")
    const settings = JSON.parse(fs.readFileSync(manifest))
    settings.host_permissions = [origin + "/*"]
    fs.writeFileSync(manifest,JSON.stringify(settings))
    const source = path.join(ext,"database.js")
    fs.writeFileSync(source,fs.readFileSync(source,"utf8")
      .replace("  const query = concept +", `
        if ((!filter.id && fields.includes("body")) || (concept === "trail-note" && !filter.page)) {
          self.fullReads = (self.fullReads || 0) + 1
        }
        const query = concept +`)
      .replace("url: approval.href", 'url: "http://127.0.0.1:' + approval.address().port + '/" + approval.search')
      .replaceAll("https://tonk.network/",origin + "/") +
      "\nObject.assign(self, {api,database,service,search})\n")
    async function peer() {
      const context = await chromium.launchPersistentContext("", {headless:true,channel:"chromium",
        args:["--disable-extensions-except=" + ext, "--load-extension=" + ext]})
      profiles.push(context)
      const worker = context.serviceWorkers()[0] || await context.waitForEvent("serviceworker")
      function timed(promise) {
        return Promise.race([promise,new Promise((_,reject) =>
          setTimeout(() => reject(Error("Timed out waiting for worker")),30000).unref())])
      }
      return {
        fullReads:() => worker.evaluate(() => self.fullReads || 0),
        async synced(space) {
          return timed(worker.evaluate(async space => {
            const key = "sync:" + space
            while ((await chrome.storage.session.get(key))[key]?.state !== "synced") {
              await new Promise(resolve => setTimeout(resolve,50))
            }
          },space))
        },
        alarm:() => worker.evaluate(async () => {
          const alarm = await chrome.alarms.get("sync")
          await chrome.alarms.create("sync", {when:Date.now()+100, periodInMinutes:alarm.periodInMinutes})
          return alarm.periodInMinutes
        }),
        root:space => worker.evaluate(async space => {
          const key = "search-v1-" + space
          const saved = (await chrome.storage.local.get(key))[key]
          return saved && JSON.parse(saved.snapshot).root
        }, space),
        rebuild:space => worker.evaluate(space => self.search(space,"repository/"+space+"/branch/main",null,"Read"),space),
        shared:(space,query) => worker.evaluate(async ([space,query]) => (await self.service()).sharedSearch(space,query),[space,query]),
        async panel() {
          const page = await context.newPage()
          await page.goto(new URL("panel.html",worker.url()).href)
          return page
        },
        api:(...args) => timed(worker.evaluate(args => self.api(...args),args)),
        send:message => timed(worker.evaluate(msg => self.database(msg),message))
      }
    }
    console.log("Test service ready")
    const owner = await peer()
    const {did} = await owner.api("identify")
    const second = await peer()
    const device = (await second.api("identify")).did
    const [grant, answer] = JSON.parse(execFileSync("target/debug/examples/trails-test-account",[did, device]))
    async function provision(subject) {
      assert((await fetch(origin + "/_test/provision", {
        method:"POST",body:JSON.stringify({subject})
      })).ok)
    }
    await provision(grant.rootDid)
    await owner.api("identity/root","POST",{
      credentialId:grant.credentialId,delegationHex:grant.delegationHex
    })
    const provider = origin + "/ucan/"
    await owner.api("account/attach","POST",{...grant,provider,remote:provider,initializeName:false})
    const repo = await owner.api("repository/reading","PUT", {
      branch:{main:{upstream:{remote:"origin",branch:"main"}}},
      remote:{origin:{address:{Ucan:{endpoint:origin + "/ucan/"}}}}
    })
    await provision(repo.subject)
    const dest = {space:repo.name,subject:repo.subject}
    const page = {url:"https://example.org/",title:"Paper",links:[],body:"Read me carefully. Coastal navigation and maritime charts."}
    const saved = await owner.send({...dest,action:"save",page})
    assert.equal(saved.state,"saved locally")
    await owner.synced(dest.space)
    assert.equal((await owner.shared(dest.space,"Read me"))?.[0]?.url,page.url)
    const initialReads = await owner.fullReads()
    assert(initialReads > 0, "Initial publication needs a full build")
    page.body = page.body.replace("maritime", "nautical")
    await owner.send({...dest,action:"save",page})
    // A queued query observes the completed publication and background sync.
    assert.equal((await owner.send({...dest,action:"search",query:"nautical"}))[0].url,page.url)
    assert.deepEqual(await owner.shared(dest.space,"maritime"),[])
    assert.equal(await owner.fullReads(),initialReads,"An ordinary edit scanned all sources")
    const first = {quote:"Coastal",comment:"Check tide tables",prefix:"",suffix:""}
    await owner.send({...dest,action:"save",page,note:first})
    assert.equal((await owner.send({...dest,action:"search",query:"tide"}))[0].detail,first.comment)
    assert.equal(await owner.fullReads(),initialReads,"An ordinary annotation scanned all sources")
    assert.equal(await owner.root(dest.space),undefined)
    console.log("Published a replacement and an annotation without full document scans")
    const {url} = await owner.api("repository/" + repo.name + "/invite","POST",{})
    assert(url.startsWith(origin + "/space/") && url.includes("#"))
    console.log("Ticket issued")
    const reader = await peer()
    const space = await reader.send({action:"join",invite:url})
    console.log("Joined")
    const remote = {space,subject:repo.subject}
    assert.equal((await reader.send({...remote,action:"search",query:"Read me"}))[0].url,page.url)
    const other = {...page,url:"https://example.org/other",title:"Navigation",body:"Coastal navigation charts"}
    assert.equal((await reader.send({...remote,action:"read",page:other})).similar[0].url,page.url)
    assert.equal(await reader.root(space),undefined)
    assert.equal((await reader.send({...remote,action:"library"}))[0].url,page.url)
    assert.equal((await owner.send({...dest,action:"search",query:"peer two"})).length,0)
    const open = await owner.panel()
    await open.selectOption("#spaces",dest.space)
    await open.locator('#sync[data-state="synced"]').waitFor()
    await open.fill("#search input","peer two")
    await open.click("#search button")
    await open.getByText("No matches in this space.").waitFor()
    await open.evaluate(() => {
      window.transitions = []
      const sync = document.querySelector("#sync")
      new MutationObserver(() => transitions.push(sync.textContent)).observe(sync,{childList:true,subtree:true})
    })
    const note = {quote:"Read",comment:"From peer two",prefix:"",suffix:""}
    assert.equal((await reader.send({...remote,action:"save",page,note})).state,"saved locally")
    await reader.synced(space)
    assert.equal((await reader.shared(space,"peer two"))?.[0]?.detail,note.comment)
    assert.equal(await owner.alarm(),1)
    await open.locator("#saved").getByText(/From peer two/).waitFor()
    assert.deepEqual(await open.evaluate(() => transitions.slice(-2)),["syncing…","synced"])
    await open.close()
    const received = (await owner.send({...dest,action:"read",page})).notes
    assert.deepEqual(received.map(n => n.comment).sort(),[first.comment,note.comment].sort())
    assert.equal((await owner.send({...dest,action:"search",query:"peer two"}))[0].detail,note.comment)
    assert.equal((await reader.send({...remote,action:"search",query:"peer two"}))[0].detail,note.comment)
    assert.equal((await owner.shared(dest.space,"peer two"))?.[0]?.detail,note.comment)
    assert.equal(await owner.root(dest.space),undefined)
    await owner.rebuild(dest.space)
    await reader.rebuild(space)
    assert.ok(await owner.root(dest.space))
    assert.deepEqual(await owner.root(dest.space),await reader.root(remote.space))
    console.log("Passlink, bidirectional Dialog sync and matching search roots passed")
    await owner.send({action:"refreshAccount"})
    assert.equal(await second.send({action:"account"}),null)
    await assert.rejects(second.send({action:"login"}),/Sign-in declined/)
    assert.equal(audience,device)
    delivery = {...grant,remote:provider}
    await assert.rejects(second.send({action:"login"}),/Could not verify/)
    assert.equal(await second.send({action:"account"}),null)
    delivery = {...answer,remote:provider}
    const panel = await second.panel()
    await panel.click("#login")
    await panel.locator("#spaces").waitFor()
    const account = await second.send({action:"account"})
    assert.equal(account.rootDid,grant.rootDid)
    console.log("Account linked", account.accountState)
    const spaces = await second.send({action:"list"})
    assert(spaces.some(row => row.subject === repo.subject), "Missing account space")
    await panel.selectOption("#spaces",repo.name)
    await panel.click("#library")
    await panel.locator("#saved a").waitFor()
    assert.equal(await panel.locator("#saved a").getAttribute("href"),page.url)
    await panel.click("#manage")
    await panel.click("#logout")
    await panel.locator("#login").waitFor()
    assert.equal(await second.send({action:"account"}),null)
    assert.equal((await second.send({action:"list"})).length,0)
    console.log("Account login, space discovery and logout passed")

    // Simulate a separate application writing a page without publishing.
    // An old negative result must never hide a new document.
    const base = "repository/" + space + "/branch/main"
    await reader.api(base + "/evaluate?transact=true","POST",`trail-page!:
  this: urn:uuid:7e24607c-e703-49d7-9836-abc702867fab
  url: "https://example.org/external"
  title: "Unpublished"
  links: "[]"
  body: "lighthouse"
`)
    assert.equal(await reader.shared(space,"lighthouse"),undefined)
    const hits = await reader.send({...remote,action:"search",query:"lighthouse"})
    assert.equal(hits[0].url,"https://example.org/external")
    console.log("External edit rejected stale postings and rebuilt locally")
  } finally {
    for (const profile of profiles) await profile.close()
    approval.close()
    server.kill()
    fs.rmSync(ext,{recursive:true,force:true})
  }
}
test().catch(error => { console.error(error); process.exitCode = 1 })
