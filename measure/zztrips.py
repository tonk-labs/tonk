# Adds to a tonk checkout: a delay and a log for every request the local access service answers, and the test zz_trips.
# usage: python3 zztrips.py CHECKOUT
import sys
d=sys.argv[1]
def sub(p,a,b):
    p=d+'/'+p; s=open(p).read(); assert s.count(a)==1,(p,s.count(a),a); open(p,'w').write(s.replace(a,b))
sub('rust/tonk-access-service/src/helpers/server.rs','''                                    async move {
                                        handle_request(req, authorizer, shortcuts, deployment, registration).await
                                    }
''','''                                    async move {
                                        use http_body_util::BodyExt as _;
                                        use std::io::Write as _;
                                        let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
                                        let path = req.uri().path().to_owned();
                                        let head = |name: &str| req.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
                                        let (method, agent, up, socket) = (req.method().to_string(), head("user-agent"), head("content-length"), live::is_upgrade(&req));
                                        let who = agent.rsplit(' ').next().unwrap_or_default().to_owned();
                                        let half = if path.starts_with("/_test") { 0 } else { std::env::var("ZZ_DELAY").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) / 2 };
                                        let begin = now();
                                        tokio::time::sleep(std::time::Duration::from_millis(half)).await;
                                        let answer = handle_request(req, authorizer, shortcuts, deployment, registration).await;
                                        tokio::time::sleep(std::time::Duration::from_millis(half)).await;
                                        if let (Ok(log), Ok(answer)) = (std::env::var("ZZ_LOG"), &answer) {
                                            let said = |name: &str| answer.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
                                            let line = serde_json::json!({ "s": begin, "e": now(), "m": method, "path": path, "who": who, "up": up, "down": answer.body().size_hint().exact(), "status": answer.status().as_u16(), "socket": socket, "cmd": said("UCAN-Command"), "sub": said("UCAN-Subject").chars().rev().take(6).collect::<String>().chars().rev().collect::<String>(), "arg": said("UCAN-Arguments").chars().take(160).collect::<String>() }).to_string() + "\\n";
                                            if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(log) { let _ = file.write_all(line.as_bytes()); }
                                            let _ = answer.body().clone().boxed();
                                        }
                                        answer
                                    }
''')
sub('rust/tonk-access-service/src/helpers/server.rs','                                        use http_body_util::BodyExt as _;\n','                                        use hyper::body::Body as _;\n')
sub('rust/tonk-access-service/src/helpers/server.rs','                                            let _ = answer.body().clone().boxed();\n','')
sub('rust/tonk-ui/src/helpers.rs','            caps.accept_insecure_certs(true)?;\n            // Every origin','''            caps.accept_insecure_certs(true)?;
            static ZZ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
            caps.add_arg(&format!("--user-agent=Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36 zz{}", ZZ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)))?;
            // Every origin''')
p=d+'/rust/tonk-ui/src/account_flow.rs'; s=open(p).read()
m='    #[dialog_common::test]\n    async fn it_renames_a_space_from_the_hub('; assert s.count(m)==1
t=r'''    fn zz_now() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64 }

    fn zz_log() -> Vec<serde_json::Value> {
        std::env::var("ZZ_LOG").ok().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    /// Wait until `who` read and wrote no block for `ms`; asking whether a
    /// head moved goes on all the time and is no work.
    async fn zz_quiet(who: &str, ms: u64) {
        let begin = zz_now();
        loop {
            let last = zz_log().iter().filter(|r| r["who"] == who && r["cmd"].as_str().is_some_and(|c| c.contains("archive"))).filter_map(|r| r["e"].as_u64()).max().unwrap_or(0).max(begin);
            if zz_now() > last + ms || zz_now() > begin + 180_000 { return; }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn zz_mark(step: &str, who: &str, begin: u64, shown: u64) {
        println!("ZZMARK {}", serde_json::json!({ "step": step, "who": who, "begin": begin, "shown": shown, "quiet": zz_now() }));
    }

    const ZZ_PAGE: &str = r##"attribute!: &zzpost/body
  description: A post's text
  the: xyz.tonk.zzpost/body
  as: text

concept!: &zzpost
  with:
    body: zzpost/body

concept!: &zzlog
  with:
    line: { description: A line, the: xyz.tonk.zzlog/line, as: text }

concept!: &zzperson
  with:
    slug: { description: A short name, the: xyz.tonk.zzperson/slug, as: text }
    name: { description: The name shown, the: xyz.tonk.zzperson/name, as: text }

concept!: &zztask
  with:
    title: { description: What to do, the: xyz.tonk.zztask/title, as: text }
    owner: { description: The short name of who does it, the: xyz.tonk.zztask/owner, as: text }

concept!: &zzcard
  with:
    title: { description: What to do, the: xyz.tonk.zzcard/title, as: text }
    who: { description: The name of who does it, the: xyz.tonk.zzcard/who, as: text }

rule!:
  description: A task with the name of the person who does it
  assert: zzcard
  when:
    - assert: zztask
      where: { this: ?this, title: ?title, owner: ?slug }
    - assert: zzperson
      where: { this: ?person, slug: ?slug, name: ?who }

event!: &on/zz-publish
  type: "submit"
  prevent-default: true
  where:
    body: ".currentTarget.elements.body.value"
    time: ".timeStamp"

command!: &zzpublish
  with:
    body: { description: The post body to publish, the: xyz.tonk.zzpost.publish/body, as: text }
    time: { description: When it was published, the: xyz.tonk.zzpost.publish/time, as: float }

rule!:
  assert!: zzpost
  when:
    - assert: zzpublish
      where: { this: ?this, body: ?body }

view!:
  this: zzpost
  show:
    link: |
      <p class="zzpost">{body}</p>

view!:
  this: zzcard
  show:
    link: |
      <p class="zzcard">{title} by {who}</p>

concept!: &zzpage
  this: id:zz/page
  with:
    repo:
      description: The space repository
      the: xyz.tonk.site/repo
      as: text
    branch:
      description: The space branch
      the: xyz.tonk.site/branch
      as: text

view!:
  this: zzpage
  show:
    ui: |
      <h1>Posts</h1>
      <form on:zz-publish=zzpublish>
        <textarea name="body" rows="4" cols="50"></textarea>
        <button type="submit">Post</button>
      </form>
      <tonk-display with="{branch}@{repo}" model=zzpost view=link></tonk-display>

route!:
  this: id:route/zz
  path: "/zz"
  concept: zzpage

concept!: &zzboard
  this: id:zz/board
  with:
    repo:
      description: The space repository
      the: xyz.tonk.site/repo
      as: text
    branch:
      description: The space branch
      the: xyz.tonk.site/branch
      as: text

view!:
  this: zzboard
  show:
    ui: |
      <h1>Board</h1>
      <tonk-display with="{branch}@{repo}" model=zzcard view=link></tonk-display>

route!:
  this: id:route/zzboard
  path: "/zzboard"
  concept: zzboard
"##;

    /// The time at which `selector` stood at least `n` times in the space's
    /// view with `text` in one of them, looked for from inside the page.
    async fn zz_shown(driver: &WebDriver, selector: &str, n: usize, text: &str, secs: u64) -> Result<u64> {
        let end = zz_now() + secs * 1000;
        loop {
            if enter_space_view(driver).await.is_ok() {
                let r = driver.execute_async(r#"const [sel, n, text, wait, done] = arguments; const t0 = Date.now();
                    const all = (r, o = []) => { o.push(...r.querySelectorAll(sel)); for (const e of r.querySelectorAll("*")) if (e.shadowRoot) all(e.shadowRoot, o); return o; };
                    const look = () => { const f = all(document); if (f.length >= n && f.some(e => e.textContent.includes(text))) done(Date.now()); else if (Date.now() - t0 > wait) done(0); else setTimeout(look, 5); }; look();"#,
                    vec![serde_json::json!(selector), serde_json::json!(n), serde_json::json!(text), serde_json::json!(1500)]).await;
                if let Ok(r) = r && let Some(at) = r.json().as_u64() && at > 0 { return Ok(at); }
            }
            if zz_now() > end {
                enter_space_view(driver).await.ok();
                let has = driver.execute("return document.body.innerText.slice(0, 600)", vec![]).await.map(|r| r.json().to_string()).unwrap_or_default();
                anyhow::bail!("{selector} {n} {text:?} never shown: {has}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn zz_send(driver: &WebDriver, text: &str) -> Result<u64> {
        enter_space_view(driver).await?;
        let r = driver.execute(r#"const deep = (root, sel) => { const f = root.querySelector(sel); if (f) return f; for (const e of root.querySelectorAll("*")) if (e.shadowRoot) { const g = deep(e.shadowRoot, sel); if (g) return g; } return null; };
            const form = deep(document, "form"); form.elements.body.value = arguments[0]; const t = Date.now(); form.requestSubmit(); return t;"#, vec![serde_json::json!(text)]).await?;
        r.json().as_u64().context("no time")
    }

    async fn zz_stop_worker(driver: &WebDriver) -> Result<()> {
        driver.enter_default_frame().await?;
        driver.goto("about:blank").await?;
        let tools = ChromeDevTools::new(driver.handle.clone());
        tools.execute_cdp("ServiceWorker.enable").await?;
        tools.execute_cdp("ServiceWorker.stopAllWorkers").await?;
        tokio::time::sleep(Duration::from_secs(1)).await;
        Ok(())
    }

    #[dialog_common::test]
    async fn zz_trips(env: TestEnvironment) -> Result<()> {
        let big: usize = std::env::var("ZZ_BIG").ok().and_then(|v| v.parse().ok()).unwrap_or(10);
        // zz1: whoever holds the space
        let owner = driver_with_prf(&env).await?;
        sign_up(&owner, &env, "owner@example.com").await?;
        let key = create_space_awaiting_remote(&owner, "Line Garden", true).await?;
        let base = format!("/api/repository/{key}/branch/main");
        let write = async |text: String| -> Result<()> {
            let w = post_yaml(&owner, &format!("{base}/evaluate"), &text).await?;
            anyhow::ensure!(w["status"] == 200, "write: {w}");
            Ok(())
        };
        write(ZZ_PAGE.to_owned()).await?;
        for part in 0..big { write((0..300).map(|i| format!("zzlog!:\n  line: \"line {} {}\"\n\n", part * 300 + i, "x".repeat(60))).collect()).await?; }
        write((0..30).map(|i| format!("zzperson!:\n  slug: \"p{i}\"\n  name: \"Person {i}\"\n\n")).chain((0..200).map(|i| format!("zztask!:\n  title: \"task {i}\"\n  owner: \"p{}\"\n\n", i % 30))).collect()).await?;
        write("zzpost!:\n  body: \"the first post\"\n".to_owned()).await?;
        for _ in 0..20 { let r = post_json(&owner, &format!("{base}/sync/push"), serde_json::json!({})).await?; if r["status"] == 200 { break; } tokio::time::sleep(Duration::from_millis(500)).await; }
        let invited = post_json(&owner, &format!("/api/repository/{key}/invite"), serde_json::json!({ "baseUrl": env.tonk_web.join("join")? })).await?;
        let url = successful_body("invite", &invited)["url"].as_str().context("url")?.to_string();
        let page = env.tonk_web.join(&format!("space/{key}/zz"))?.to_string();
        let board = env.tonk_web.join(&format!("space/{key}/zzboard"))?.to_string();
        owner.goto(&page).await?;
        zz_shown(&owner, ".zzpost", 1, "the first post", 60).await?;
        zz_quiet("zz1", 4000).await;

        // zz2: a browser that never saw tonk
        let guest = env.blank_driver().await?;
        let t = zz_now();
        guest.goto(env.tonk_web.as_str()).await?;
        wait_for_service_worker(&guest).await?;
        let shown = loop {
            if enter_guest(&guest).await.is_ok() && let Ok(r) = guest.execute("return document.body.innerText.trim().length > 20 ? Date.now() : 0", vec![]).await && r.json().as_u64().unwrap_or(0) > 0 { break r.json().as_u64().unwrap(); }
            anyhow::ensure!(zz_now() < t + 90_000, "home never shown");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        zz_quiet("zz2", 4000).await;
        zz_mark("1 first load", "zz2", t, shown);
        guest.quit().await?;

        // zz3: someone with an account who gets the link
        let guest = driver_with_prf(&env).await?;
        let t = zz_now();
        sign_up(&guest, &env, "guest@example.com").await?;
        let shown = zz_now();
        zz_quiet("zz3", 4000).await;
        zz_mark("0 new account", "zz3", t, shown);
        let t = zz_now();
        guest.goto(&url).await?;
        let shown = loop {
            guest.enter_default_frame().await?;
            if guest.current_url().await?.path().starts_with("/space/") && enter_space_view(&guest).await.is_ok()
                && let Ok(r) = guest.execute(r#"const text = r => { let t = r.textContent || ""; for (const e of r.querySelectorAll("*")) if (e.shadowRoot) t += text(e.shadowRoot); return t; }; return document.body && text(document.body).trim().length > 5 ? Date.now() : 0"#, vec![]).await
                && r.json().as_u64().unwrap_or(0) > 0 { break r.json().as_u64().unwrap(); }
            anyhow::ensure!(zz_now() < t + 120_000, "join never showed the space: {}", page_diagnostic_state(&guest).await);
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        zz_quiet("zz3", 4000).await;
        zz_mark("2 join by link", "zz3", t, shown);
        guest.enter_default_frame().await?;
        guest.screenshot(std::path::Path::new(&format!("{}-join.png", std::env::var("ZZ_LOG")?))).await.ok();
        let t = zz_now();
        guest.goto(&board).await?;
        let shown = zz_shown(&guest, ".zzcard", 200, "by Person 29", 120).await?;
        zz_quiet("zz3", 4000).await;
        zz_mark("6 page through a rule, all held, first time", "zz3", t, shown);
        guest.enter_default_frame().await?;
        let t = zz_now();
        guest.goto(&page).await?;
        let shown = zz_shown(&guest, ".zzpost", 1, "the first post", 120).await?;
        zz_quiet("zz3", 4000).await;
        zz_mark("6b plain page, first time", "zz3", t, shown);
        zz_stop_worker(&guest).await?;
        zz_quiet("zz3", 4000).await;
        let t = zz_now();
        guest.goto(&page).await?;
        let shown = zz_shown(&guest, ".zzpost", 1, "the first post", 60).await?;
        zz_quiet("zz3", 4000).await;
        zz_mark("3 second opening, worker stopped", "zz3", t, shown);
        zz_stop_worker(&guest).await?;
        zz_quiet("zz3", 4000).await;
        let t = zz_now();
        guest.goto(&board).await?;
        let shown = zz_shown(&guest, ".zzcard", 200, "by Person 29", 60).await?;
        zz_quiet("zz3", 4000).await;
        zz_mark("3b page through a rule, second opening", "zz3", t, shown);
        guest.enter_default_frame().await?;
        guest.goto(&page).await?;
        zz_shown(&guest, ".zzpost", 1, "the first post", 60).await?;
        zz_quiet("zz3", 4000).await;
        for i in 0..5 {
            let text = format!("saved {i}");
            let t = zz_send(&guest, &text).await?;
            let mine = zz_shown(&guest, ".zzpost", 1, &text, 30).await?;
            let theirs = zz_shown(&owner, ".zzpost", 1, &text, 60).await?;
            zz_quiet("zz3", 4000).await; zz_quiet("zz1", 4000).await;
            zz_mark(&format!("4 save {i}"), "zz3", t, mine);
            zz_mark(&format!("5 other device {i}"), "zz1", t, theirs);
        }
        // the same writes for whoever holds everything
        for i in 0..3 {
            let text = format!("owner {i}");
            let t = zz_send(&owner, &text).await?;
            let mine = zz_shown(&owner, ".zzpost", 1, &text, 30).await?;
            let theirs = zz_shown(&guest, ".zzpost", 1, &text, 60).await?;
            zz_quiet("zz1", 4000).await; zz_quiet("zz3", 4000).await;
            zz_mark(&format!("4o save {i}"), "zz1", t, mine);
            zz_mark(&format!("5o other device {i}"), "zz3", t, theirs);
        }
        // somebody else adds much; the page that reads it is not open here
        guest.enter_default_frame().await?;
        let more = |from: usize, n: usize| (from..from + n).map(|i| format!("zztask!:\n  title: \"task {i}\"\n  owner: \"p{}\"\n\nzzlog!:\n  line: \"more {i} {}\"\n\n", i % 30, "y".repeat(60))).collect::<String>();
        owner.enter_default_frame().await?;
        write(more(1000, 200)).await?;
        tokio::time::sleep(Duration::from_secs(8)).await;
        zz_quiet("zz1", 4000).await; zz_quiet("zz3", 4000).await;
        let t = zz_now();
        guest.goto(&board).await?;
        let shown = zz_shown(&guest, ".zzcard", 400, "task 1199 by", 120).await?;
        zz_quiet("zz3", 4000).await;
        zz_mark("6c rule page after others added 200 tasks", "zz3", t, shown);
        guest.quit().await?;
        // zz4: joins, and opens the page that reads through a rule while the space still comes
        let guest = driver_with_prf(&env).await?;
        sign_up(&guest, &env, "third@example.com").await?;
        zz_quiet("zz4", 4000).await;
        guest.goto(&url).await?;
        let begin = zz_now();
        loop {
            guest.enter_default_frame().await?;
            if guest.current_url().await?.path().starts_with("/space/") && enter_space_view(&guest).await.is_ok() { break; }
            anyhow::ensure!(zz_now() < begin + 120_000, "second join never showed the space");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        guest.enter_default_frame().await?;
        let t = zz_now();
        guest.goto(&board).await?;
        let shown = zz_shown(&guest, ".zzcard", 400, "task 1199 by", 180).await?;
        zz_quiet("zz4", 4000).await;
        zz_mark("6d rule page while the space still comes", "zz4", t, shown);
        guest.quit().await?;
        owner.quit().await?;
        println!("ZZDONE");
        Ok(())
    }

'''
i=s.index(m); open(p,'w').write(s[:i]+t+s[i:])
