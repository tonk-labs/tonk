//! Real-browser service-worker load-time upgrade tests.

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "integration-tests", feature = "web-integration-tests")
))]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::io::Write as _;
    use std::path::Path;
    use std::process::Command;
    use std::time::Duration;

    use anyhow::{Context, Result, anyhow, ensure};
    use serde_json::Value;
    use thirtyfour::extensions::cdp::ChromeDevTools;
    use thirtyfour::prelude::*;

    use crate::helpers::TestEnvironment;

    async fn worker_health(driver: &WebDriver) -> Result<Value> {
        let result = driver
            .execute_async(
                r#"
                const done = arguments[arguments.length - 1];
                fetch("/api/health")
                    .then(async response => {
                        const body = await response.text();
                        try {
                            done({ status: response.status, body: JSON.parse(body) });
                        } catch (error) {
                            done({ status: response.status, error: String(error), body });
                        }
                    })
                    .catch(error => done({ error: String(error) }));
                "#,
                vec![],
            )
            .await?;
        Ok(result.json().clone())
    }

    async fn wait_for_worker_started_at(driver: &WebDriver, previous: Option<u64>) -> Result<u64> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let last = worker_health(driver)
                .await
                .unwrap_or_else(|error| serde_json::json!({ "webdriverError": error.to_string() }));
            if let Some(started_at) = last["body"]["startedAt"].as_u64()
                && previous.is_none_or(|previous| previous != started_at)
            {
                return Ok(started_at);
            }
            if tokio::time::Instant::now() >= deadline {
                let document_state = driver
                    .execute(
                        r##"
                        return {
                            count: Number(sessionStorage.getItem("tonk:test:sw-documents")) || 0,
                            roots: JSON.parse(sessionStorage.getItem("tonk:test:sw-roots") || "{}"),
                            mounted: !!document.querySelector("#tonk-root, tonk-site, tonk-account, tonk-activate"),
                            guard: sessionStorage.getItem("tonk:sw-upgrade-reload"),
                        };
                        "##,
                        vec![],
                    )
                    .await
                    .map(|value| value.json().clone())
                    .unwrap_or(Value::Null);
                return Err(anyhow!(
                    "timed out waiting for a different worker; health={last}, document={document_state}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn wait_for_guest_selector(driver: &WebDriver, selector: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            driver.enter_default_frame().await?;
            if let Ok(frame) = driver.find(By::Css("tonk-site > iframe")).await
                && frame.enter_frame().await.is_ok()
                && driver.find(By::Css(selector.to_owned())).await.is_ok()
            {
                return Ok(());
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for guest selector {selector:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn create_state_sentinels(driver: &WebDriver) -> Result<()> {
        let result = driver
            .execute_async(
                r#"
                const done = arguments[arguments.length - 1];
                (async () => {
                    const database = await new Promise((resolve, reject) => {
                        const request = indexedDB.open("tonk-sw-upgrade-sentinel", 1);
                        request.onupgradeneeded = () => request.result.createObjectStore("state");
                        request.onsuccess = () => resolve(request.result);
                        request.onerror = () => reject(request.error);
                    });
                    await new Promise((resolve, reject) => {
                        const transaction = database.transaction("state", "readwrite");
                        transaction.objectStore("state").put("preserved", "value");
                        transaction.oncomplete = resolve;
                        transaction.onerror = () => reject(transaction.error);
                    });
                    database.close();

                    const cache = await caches.open("tonk-sw-upgrade-sentinel");
                    await cache.put("/__tonk/sw-upgrade-sentinel", new Response("preserved"));
                    done({ ok: true });
                })().catch(error => done({ error: String(error) }));
                "#,
                vec![],
            )
            .await?;
        ensure!(
            result.json()["ok"] == true,
            "failed to create state sentinels: {}",
            result.json()
        );
        Ok(())
    }

    async fn state_sentinels(driver: &WebDriver) -> Result<Value> {
        let result = driver
            .execute_async(
                r#"
                const done = arguments[arguments.length - 1];
                (async () => {
                    const database = await new Promise((resolve, reject) => {
                        const request = indexedDB.open("tonk-sw-upgrade-sentinel", 1);
                        request.onsuccess = () => resolve(request.result);
                        request.onerror = () => reject(request.error);
                    });
                    const indexedDb = await new Promise((resolve, reject) => {
                        const request = database.transaction("state").objectStore("state").get("value");
                        request.onsuccess = () => resolve(request.result);
                        request.onerror = () => reject(request.error);
                    });
                    database.close();
                    const cache = await caches.open("tonk-sw-upgrade-sentinel");
                    const response = await cache.match("/__tonk/sw-upgrade-sentinel");
                    done({ indexedDb, cache: response ? await response.text() : null });
                })().catch(error => done({ error: String(error) }));
                "#,
                vec![],
            )
            .await?;
        Ok(result.json().clone())
    }

    async fn wait_for_mounted_worker(driver: &WebDriver, started_at: u64) -> Result<Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut last = Value::Null;
        loop {
            let state = driver
                .execute_async(
                    r##"
                    const done = arguments[arguments.length - 1];
                    Promise.all([
                        navigator.serviceWorker.getRegistration(),
                        fetch("/api/health").then(response => response.json()),
                    ]).then(([registration, health]) => done({
                        health,
                        controlled: !!navigator.serviceWorker.controller,
                        active: registration?.active?.state || null,
                        installing: registration?.installing?.state || null,
                        waiting: registration?.waiting?.state || null,
                        mounted: !!document.querySelector("#tonk-root, tonk-site, tonk-account, tonk-activate"),
                        guard: sessionStorage.getItem("tonk:sw-upgrade-reload"),
                        documents: Number(sessionStorage.getItem("tonk:test:sw-documents")) || 0,
                        roots: JSON.parse(sessionStorage.getItem("tonk:test:sw-roots") || "{}"),
                    })).catch(error => done({ error: String(error) }));
                    "##,
                    vec![],
                )
                .await;
            if let Ok(state) = state {
                last = state.json().clone();
                if last["health"]["startedAt"].as_u64() == Some(started_at)
                    && last["mounted"] == true
                {
                    return Ok(last);
                }
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for the cached page to mount under worker {started_at}: {last}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn worker_build_id(script_path: &Path) -> Result<String> {
        let script = std::fs::read_to_string(script_path)
            .with_context(|| format!("read {}", script_path.display()))?;
        let build_ids = script
            .lines()
            .filter_map(|line| {
                line.strip_prefix("const BUILD_ID = \"")
                    .and_then(|value| value.strip_suffix("\";"))
            })
            .collect::<Vec<_>>();
        ensure!(build_ids.len() == 1, "expected exactly one worker build id");
        let build = build_ids[0];
        ensure!(
            build.len() == 16
                && build
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "worker build id is malformed: {build:?}"
        );
        Ok(build.to_owned())
    }

    fn cache_belongs_to_build(name: &str, build: &str) -> bool {
        name == format!("TONK_SHELL_{build}")
            || name == format!("TONK_WORKER_{build}")
            || name == format!("TONK_GENERATION_{build}")
            || name.starts_with(&format!("TONK_SHELL_STAGE_{build}_"))
            || name.starts_with(&format!("TONK_WORKER_STAGE_{build}_"))
    }

    #[derive(Debug)]
    pub(crate) struct GenerationContract {
        pub(crate) build: String,
        pub(crate) profile_library: String,
        /// Digest prefix stamped into the worker glue and re-observed from the
        /// exact ArrayBuffer handed to wasm-bindgen initialization.
        worker_wasm: String,
        /// Stable-URL members whose bytes must stay coherent with the
        /// document/worker build. Values are their manifest SHA-256 digests.
        probes: BTreeMap<String, String>,
        /// Worker-owned members are deliberately absent from the shell
        /// manifest: the browser pins the imported glue while the worker
        /// verifies and caches its Wasm. Keep their exact fixture bytes so the
        /// two-generation test still proves that A and B differ at this layer.
        worker_members: BTreeMap<String, Vec<u8>>,
    }

    fn generation_contract(root: &Path) -> Result<GenerationContract> {
        let build = worker_build_id(&root.join("service_worker.js"))?;
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(root.join("asset-manifest.json"))?)?;
        let version: Value = serde_json::from_slice(&std::fs::read(root.join("version.json"))?)?;
        ensure!(manifest["build"] == build, "manifest/worker build mismatch");
        ensure!(version["build"] == build, "version/worker build mismatch");
        let worker_wasm = version["workerWasm"]
            .as_str()
            .ok_or_else(|| anyhow!("version has no worker Wasm digest"))?
            .to_owned();
        let assets = manifest["assets"]
            .as_object()
            .ok_or_else(|| anyhow!("asset manifest has no asset map"))?;

        let select_one =
            |label: &str, predicate: &dyn Fn(&str) -> bool| -> Result<(String, String)> {
                let found = assets
                    .iter()
                    .filter(|(path, _)| predicate(path))
                    .collect::<Vec<_>>();
                ensure!(
                    found.len() == 1,
                    "expected one {label} probe, found {found:?}"
                );
                let (path, digest) = found[0];
                let digest = digest
                    .as_str()
                    .ok_or_else(|| anyhow!("{label} digest is not a string"))?;
                Ok((path.clone(), digest.to_owned()))
            };

        let mut probes = BTreeMap::new();
        let profile_library = assets
            .get("/library/profile.clj")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("asset manifest has no profile library digest"))?
            .to_owned();
        for (path, digest) in [
            select_one("document", &|path| path == "/")?,
            select_one("UI Wasm", &|path| {
                path.starts_with("/ui-") && path.ends_with("_bg.wasm")
            })?,
            select_one("guest glue", &|path| {
                path.starts_with("/guest/guest-") && path.ends_with(".js")
            })?,
            select_one("guest Wasm", &|path| {
                path.starts_with("/guest/guest_bg-") && path.ends_with(".wasm")
            })?,
        ] {
            probes.insert(path, digest);
        }
        let worker_members = ["service_worker.js", "worker.js", "worker_bg.wasm"]
            .into_iter()
            .map(|path| {
                Ok((
                    path.to_owned(),
                    std::fs::read(root.join(path))
                        .with_context(|| format!("read worker member {path}"))?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        Ok(GenerationContract {
            build,
            profile_library,
            worker_wasm,
            probes,
            worker_members,
        })
    }

    fn encode_u32_leb(mut value: u32) -> Vec<u8> {
        let mut encoded = Vec::new();
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            encoded.push(byte);
            if value == 0 {
                return encoded;
            }
        }
    }

    /// Append a valid custom section. Engines ignore custom sections, so B's
    /// Wasm remains executable while being byte-distinct from A.
    fn append_wasm_generation_marker(path: &Path) -> Result<()> {
        let name = b"tonk-integration-generation-b";
        let mut payload = encode_u32_leb(name.len() as u32);
        payload.extend_from_slice(name);
        let mut section = vec![0];
        section.extend_from_slice(&encode_u32_leb(payload.len() as u32));
        section.extend_from_slice(&payload);
        std::fs::OpenOptions::new()
            .append(true)
            .open(path)?
            .write_all(&section)?;
        Ok(())
    }

    fn distinguish_generation_b(root: &Path) -> Result<()> {
        fn visit(path: &Path) -> Result<()> {
            for entry in std::fs::read_dir(path)? {
                let entry = entry?;
                let path = entry.path();
                if entry.file_type()?.is_dir() {
                    visit(&path)?;
                    continue;
                }
                if path.extension().and_then(|extension| extension.to_str()) == Some("wasm") {
                    append_wasm_generation_marker(&path)?;
                }
            }
            Ok(())
        }
        visit(root)?;

        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(root.join("index.html"))?,
            "<!-- integration generation B: index.html -->"
        )?;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(root.join("worker.js"))?,
            "// integration generation B worker glue"
        )?;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(guest_glue(root)?)?,
            "// integration generation B guest glue"
        )?;
        Ok(())
    }

    /// Put the navigation counter in the served document itself so every
    /// WebDriver observes the same lifecycle evidence. Session storage spans
    /// same-tab reloads but not test environments; the root map records which
    /// observed documents reached the application mount before a later reload.
    fn instrument_generation_documents(root: &Path) -> Result<()> {
        let index_path = root.join("index.html");
        let index = std::fs::read_to_string(&index_path)?;
        let marker = "data-tonk-test-sw-documents";
        ensure!(
            !index.contains(marker),
            "document probe is already installed"
        );
        let probe = r##"<script data-tonk-test-sw-documents>
            (() => {
                const countKey = "tonk:test:sw-documents";
                const rootsKey = "tonk:test:sw-roots";
                const documentNumber = (Number(sessionStorage.getItem(countKey)) || 0) + 1;
                sessionStorage.setItem(countKey, String(documentNumber));
                const roots = JSON.parse(sessionStorage.getItem(rootsKey) || "{}");
                roots[documentNumber] = false;
                sessionStorage.setItem(rootsKey, JSON.stringify(roots));
                const recordRoot = () => {
                    if (!document.querySelector("#tonk-root, tonk-site, tonk-account, tonk-activate")) return;
                    const roots = JSON.parse(sessionStorage.getItem(rootsKey) || "{}");
                    roots[documentNumber] = true;
                    sessionStorage.setItem(rootsKey, JSON.stringify(roots));
                };
                new MutationObserver(recordRoot).observe(document, { childList: true, subtree: true });
                recordRoot();
            })();
        </script>
        "##;
        let instrumented = index.replacen("</head>", &format!("{probe}</head>"), 1);
        ensure!(
            instrumented != index,
            "generation document has no closing head"
        );
        std::fs::write(&index_path, instrumented)?;
        Ok(())
    }

    fn stamp_generation(root: &Path) -> Result<()> {
        // Runtime remapping wins for binaries from the `tests-e2e` archive:
        // their compile-time manifest path names the discarded Nix sandbox.
        let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
            .unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_string());
        let stamp = Path::new(&manifest_dir)
            .join("scripts")
            .join("stamp-service-worker.sh");
        let output = Command::new(&stamp)
            .arg(root)
            .output()
            .with_context(|| format!("run {}", stamp.display()))?;
        ensure!(
            output.status.success(),
            "generation stamp failed: status={} stdout={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    fn copy_artifact_tree(source: &Path, destination: &Path) -> Result<()> {
        std::fs::create_dir(destination)
            .with_context(|| format!("create generation {}", destination.display()))?;
        for entry in std::fs::read_dir(source)
            .with_context(|| format!("enumerate generation {}", source.display()))?
        {
            let entry = entry?;
            let source_path = entry.path();
            let destination_path = destination.join(entry.file_name());
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                copy_artifact_tree(&source_path, &destination_path)?;
            } else if file_type.is_file() {
                std::fs::copy(&source_path, &destination_path).with_context(|| {
                    format!(
                        "copy artifact {} to {}",
                        source_path.display(),
                        destination_path.display()
                    )
                })?;
            } else {
                return Err(anyhow!(
                    "unsupported artifact member {}",
                    source_path.display()
                ));
            }
        }
        Ok(())
    }

    fn prepare_second_generation(
        env: &TestEnvironment,
    ) -> Result<(GenerationContract, GenerationContract)> {
        let generation_a = env.deployment_root.join("generation-a");
        let generation_b = env.deployment_root.join("generation-b");
        ensure!(
            !generation_b.exists(),
            "second generation already exists at {}",
            generation_b.display()
        );
        instrument_generation_documents(&generation_a)?;
        stamp_generation(&generation_a)?;
        let generation_a_contract = generation_contract(&generation_a)?;
        copy_artifact_tree(&generation_a, &generation_b)?;

        // Make every load-bearing layer byte-distinct while keeping each Wasm
        // module valid, then run the real publisher over the complete graph.
        distinguish_generation_b(&generation_b)?;
        stamp_generation(&generation_b)?;
        let generation_b_contract = generation_contract(&generation_b)?;
        ensure!(
            generation_a_contract.build != generation_b_contract.build,
            "A and B must have distinct build ids"
        );
        ensure!(
            generation_a_contract
                .probes
                .keys()
                .eq(generation_b_contract.probes.keys()),
            "A and B must expose the same stable probe URLs"
        );
        for (path, digest_a) in &generation_a_contract.probes {
            ensure!(
                generation_b_contract.probes.get(path) != Some(digest_a),
                "generation probe {path} is byte-identical across A and B"
            );
        }
        ensure!(
            generation_a_contract
                .worker_members
                .keys()
                .eq(generation_b_contract.worker_members.keys()),
            "A and B must expose the same worker-owned members"
        );
        for (path, bytes_a) in &generation_a_contract.worker_members {
            ensure!(
                generation_b_contract.worker_members.get(path) != Some(bytes_a),
                "worker-owned generation member {path} is byte-identical across A and B"
            );
        }
        Ok((generation_a_contract, generation_b_contract))
    }

    /// The guest glue of `root`, which the portal injects into every guest.
    fn guest_glue(root: &Path) -> Result<std::path::PathBuf> {
        std::fs::read_dir(root.join("guest"))?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("guest-") && name.ends_with(".js"))
            })
            .ok_or_else(|| anyhow!("generation has no guest glue"))
    }

    /// Record `generation` in the guest realm, so a test can tell which
    /// guest runtime a mounted site is running.
    fn mark_guest_generation(root: &Path, generation: &str) -> Result<()> {
        let glue = guest_glue(root)?;
        let source = std::fs::read_to_string(&glue)?;
        let marker = "globalThis.__tonkTestGuestGeneration = ";
        let unmarked = source
            .split_once(&format!("\n{marker}"))
            .map_or(source.as_str(), |(before, _)| before);
        std::fs::write(&glue, format!("{unmarked}\n{marker}{generation:?};\n"))?;
        Ok(())
    }

    /// A and B whose top-level documents are identical and whose guest
    /// runtimes differ, the shape of a deploy that changed only guest code.
    fn prepare_guest_only_generation(
        env: &TestEnvironment,
    ) -> Result<(GenerationContract, GenerationContract)> {
        let generation_a = env.deployment_root.join("generation-a");
        let generation_b = env.deployment_root.join("generation-b");
        instrument_generation_documents(&generation_a)?;
        mark_guest_generation(&generation_a, "A")?;
        stamp_generation(&generation_a)?;
        let generation_a_contract = generation_contract(&generation_a)?;
        copy_artifact_tree(&generation_a, &generation_b)?;
        mark_guest_generation(&generation_b, "B")?;
        stamp_generation(&generation_b)?;
        let generation_b_contract = generation_contract(&generation_b)?;
        ensure!(
            generation_a_contract.build != generation_b_contract.build,
            "A and B must have distinct build ids"
        );
        let page = |root: &Path| -> Result<Value> {
            let version = std::fs::read_to_string(root.join("version.json"))?;
            Ok(serde_json::from_str::<Value>(&version)?["page"].clone())
        };
        ensure!(
            page(&generation_a)? == page(&generation_b)?,
            "a guest-only change must keep the page build"
        );
        Ok((generation_a_contract, generation_b_contract))
    }

    /// Which guest runtime the mounted top-level site is running.
    /// Wait until the worker serving this page reports `build`.
    async fn wait_for_worker_build(driver: &WebDriver, build: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        loop {
            let health = worker_health(driver).await?;
            if health["body"]["build"].as_str() == Some(build) {
                return Ok(());
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for the successor worker: {health}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn wait_for_guest_generation(driver: &WebDriver, generation: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        let mut last = Value::Null;
        loop {
            driver.enter_default_frame().await?;
            if let Ok(frame) = driver.find(By::Css("tonk-site > iframe")).await
                && frame.enter_frame().await.is_ok()
                && let Ok(value) = driver
                    .execute(
                        "return globalThis.__tonkTestGuestGeneration ?? null;",
                        vec![],
                    )
                    .await
            {
                last = value.json().clone();
                if last == generation {
                    driver.enter_default_frame().await?;
                    return Ok(());
                }
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for guest generation {generation}; last={last}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The mounted top-level guest's rendered text, once it is non-empty and
    /// unchanged across two reads.
    async fn settled_guest_text(driver: &WebDriver) -> Result<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut last = String::new();
        loop {
            driver.enter_default_frame().await?;
            let mut current = String::new();
            if let Ok(frame) = driver.find(By::Css("tonk-site > iframe")).await
                && frame.enter_frame().await.is_ok()
                && let Ok(text) = driver
                    .execute(
                        r#"
                        const skipped = new Set(["STYLE", "SCRIPT", "TEMPLATE"]);
                        const text = node => [...node.childNodes].map(child =>
                            child.nodeType === Node.TEXT_NODE
                                ? child.textContent
                                : child.nodeType === Node.ELEMENT_NODE && !skipped.has(child.tagName)
                                    ? (child.shadowRoot ? text(child.shadowRoot) + " " : "") + text(child)
                                    : "").join(" ");
                        return document.body ? text(document.body).replace(/\s+/g, " ") : "";
                        "#,
                        vec![],
                    )
                    .await
            {
                current = text.json().as_str().unwrap_or_default().trim().to_owned();
            }
            driver.enter_default_frame().await?;
            if !current.is_empty() && current == last {
                return Ok(current);
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for settled guest text; last={last:?} html={html}",
                html = driver
                    .execute(
                        r#"const frame = document.querySelector("tonk-site > iframe");
                           return frame?.contentDocument?.body?.innerHTML?.slice(0, 1500) ?? null;"#,
                        vec![],
                    )
                    .await
                    .map(|value| value.json().to_string())
                    .unwrap_or_default()
            );
            last = current;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Make the worker at `path` one that holds another profile library than
    /// the build's: what the build read of the library is in the worker's own
    /// data (`tonk-library-facts`), beside the version of the text it was read
    /// from. Facts that don't read are passed over for the text the worker is
    /// served, as every worker before them did, and the version is made that
    /// of `held` in place of `shipped`, so each generation installs its own
    /// library under its own version. It is made a minute earlier too, for only
    /// a later library takes the place of another.
    fn hold_library_text(path: &Path, shipped: &str, held: &str) -> Result<()> {
        // `tonk_library_facts::rows::Rows` as DAG-CBOR: two fields, `facts`
        // the first.
        const FACTS: &[u8] = b"\xa2efacts";
        const PASSED_OVER: &[u8] = b"\xa2eFACTS";
        fn replace(bytes: &mut [u8], from: &[u8], to: &[u8]) -> usize {
            assert_eq!(from.len(), to.len(), "the data keeps its place");
            let mut found = 0;
            for at in 0..=bytes.len().saturating_sub(from.len()) {
                if bytes[at..].starts_with(from) {
                    bytes[at..at + to.len()].copy_from_slice(to);
                    found += 1;
                }
            }
            found
        }
        let version = |text: &str| format!("seed:{}", blake3::hash(text.as_bytes()).to_hex());

        let mut worker = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        ensure!(
            replace(&mut worker, FACTS, PASSED_OVER) > 0,
            "the worker carries no facts of a library: a debug build reads the \
             library from its server, so build with `trunk build --release` for this test"
        );
        let versions = replace(
            &mut worker,
            version(shipped).as_bytes(),
            version(held).as_bytes(),
        );
        ensure!(
            versions == 1,
            "the worker names the version of its profile library {versions} times"
        );
        // `made:` and the seconds since 1970 (`tonk_library::made`).
        let made: Vec<_> = worker
            .windows(15)
            .filter(|at| at.starts_with(b"made:") && at[5..].iter().all(u8::is_ascii_digit))
            .map(<[u8]>::to_vec)
            .collect();
        let [made] = &made[..] else {
            anyhow::bail!(
                "the worker says {} times when its library was made",
                made.len()
            );
        };
        let seconds: u64 = std::str::from_utf8(&made[5..])?.parse()?;
        let earlier = format!("made:{}", seconds - 60);
        ensure!(replace(&mut worker, made, earlier.as_bytes()) == 1);
        std::fs::write(path, worker).with_context(|| format!("write {}", path.display()))
    }

    pub(crate) fn prepare_profile_library_generations(
        env: &TestEnvironment,
    ) -> Result<(GenerationContract, GenerationContract)> {
        let (_, generation_b) = prepare_second_generation(env)?;
        let generation_a_root = env.deployment_root.join("generation-a");
        let profile_library = generation_a_root.join("library/profile.clj");
        let current = std::fs::read_to_string(&profile_library)
            .with_context(|| format!("read {}", profile_library.display()))?;
        let marker = "[:hub-discover {:data-spaces-view \"\" :collection \"spaces\"}";
        // The sentence is that of the library at eff85b2ab^, the last
        // revision before that historical empty-state row was removed.
        let historical = current.replacen(
            marker,
            &format!("{marker}\n[:div {{:class \"sempty\"}} \"no spaces yet\"]"),
            1,
        );
        ensure!(
            historical != current,
            "the historical profile-library fixture must differ"
        );
        hold_library_text(
            &generation_a_root.join("worker_bg.wasm"),
            &current,
            &historical,
        )?;
        std::fs::write(&profile_library, historical)
            .with_context(|| format!("write {}", profile_library.display()))?;
        stamp_generation(&generation_a_root)?;
        let generation_a = generation_contract(&generation_a_root)?;
        ensure!(
            generation_a.build != generation_b.build,
            "the historical and current generations must have distinct build ids"
        );
        Ok((generation_a, generation_b))
    }

    #[cfg(unix)]
    pub(crate) fn promote_second_generation(env: &TestEnvironment) -> Result<()> {
        use std::os::unix::fs::symlink;

        let next = env.deployment_root.join("current-next");
        let current = env.deployment_root.join("current");
        symlink("generation-b", &next)
            .with_context(|| format!("create deployment link {}", next.display()))?;
        std::fs::rename(&next, &current).with_context(|| {
            format!(
                "atomically promote {} over {}",
                next.display(),
                current.display()
            )
        })?;
        Ok(())
    }

    async fn wait_for_mounted_build(driver: &WebDriver, build: &str) -> Result<Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        let mut last = Value::Null;
        loop {
            if let Ok(state) = driver
                .execute_async(
                    r##"
                    const expectedBuild = arguments[0];
                    const done = arguments[arguments.length - 1];
                    (async () => {
                        const registration = await navigator.serviceWorker.getRegistration();
                        const documentBuild = document.querySelector('meta[name="tonk-worker-build"]')?.content || null;
                        const lifecycle = {
                            documentBuild,
                            controlled: !!navigator.serviceWorker.controller,
                            active: registration?.active?.state || null,
                            installing: registration?.installing?.state || null,
                            waiting: registration?.waiting?.state || null,
                            mounted: !!document.querySelector("#tonk-root, tonk-site, tonk-account, tonk-activate"),
                            guard: sessionStorage.getItem("tonk:sw-upgrade-reload"),
                            evictionGuard: sessionStorage.getItem("tonk:sw-eviction-reload"),
                            testErrors: globalThis.__tonkTestErrors || [],
                            testInstallProgress: (globalThis.__tonkTestInstallProgress || []).slice(-5),
                            documents: Number(sessionStorage.getItem("tonk:test:sw-documents")) || 0,
                            roots: JSON.parse(sessionStorage.getItem("tonk:test:sw-roots") || "{}"),
                        };
                        // Polling the retiring worker's fetch boundary can
                        // itself keep that worker alive and prevent Chrome
                        // from advancing an installed successor. Wait on only
                        // registration/document state until B is actually the
                        // document, then verify its data plane and manifest.
                        if (documentBuild !== expectedBuild) {
                            done(lifecycle);
                            return;
                        }
                        const generationCache = `TONK_GENERATION_${expectedBuild}`;
                        const generationMarkerUrl = new URL(
                            `/.tonk-generation-${expectedBuild}`,
                            location.origin,
                        ).href;
                        const [healthResponse, cacheNames, manifestResponse, markerResponse] = await Promise.all([
                            fetch("/api/health"),
                            caches.keys(),
                            fetch("/asset-manifest.json", { cache: "no-store" }),
                            caches.match(generationMarkerUrl, { cacheName: generationCache }),
                        ]);
                        const healthBody = await healthResponse.text();
                        const manifestBody = await manifestResponse.text();
                        const markerBody = markerResponse ? await markerResponse.text() : "";
                        const parse = body => {
                            try { return JSON.parse(body); } catch { return null; }
                        };
                        const parsedManifest = parse(manifestBody);
                        done({
                            ...lifecycle,
                            health: parse(healthBody),
                            healthStatus: healthResponse.status,
                            healthBody: healthBody.slice(0, 200),
                            cacheNames,
                            manifest: parsedManifest && { build: parsedManifest.build },
                            manifestStatus: manifestResponse.status,
                            manifestBody: manifestBody.slice(0, 200),
                            generationMarker: parse(markerBody),
                            generationMarkerBody: markerBody.slice(0, 200),
                        });
                    })().catch(error => done({ error: String(error) }));
                    "##,
                    vec![build.into()],
                )
                .await
            {
                last = state.json().clone();
                if last["health"]["build"] == build
                    && last["health"]["worker"] == "ok"
                    && last["documentBuild"] == build
                    && last["manifest"]["build"] == build
                    && last["mounted"] == true
                {
                    return Ok(last);
                }
            }
            if tokio::time::Instant::now() >= deadline {
                // Sample only after the observation window: health fetches
                // during retirement can themselves delay worker activation.
                // The controlling worker's own log says whether it retired,
                // released its streams, and handed off its overlay, which is
                // what a successor stuck in `waiting` depends on.
                let mut health = worker_health(driver).await;
                let controller_log = health
                    .as_mut()
                    .ok()
                    .and_then(|health| health["body"].as_object_mut())
                    .and_then(|body| body.remove("log"))
                    .and_then(|log| log.as_array().cloned())
                    .map(|log| {
                        log.iter()
                            .rev()
                            .take(80)
                            .rev()
                            .filter_map(|entry| {
                                let message = entry["message"].as_str()?;
                                let at = entry["t"].as_u64().unwrap_or_default();
                                Some(format!(
                                    "{at} {}",
                                    message.chars().take(200).collect::<String>()
                                ))
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                anyhow::bail!(
                    "timed out waiting for coherent build {build}: {last}; incumbent health: {health:?}\ncontroller log:\n{}",
                    controller_log.join("\n")
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn wait_for_hub_snapshot(driver: &WebDriver) -> Result<Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut last = Value::Null;
        loop {
            driver.enter_default_frame().await?;
            if let Ok(frame) = driver.find(By::Css("tonk-site > iframe")).await
                && frame.enter_frame().await.is_ok()
                && driver.find(By::Css(".hub-page")).await.is_ok()
            {
                let snapshot = driver
                    .execute(
                        r#"
                        return {
                            text: document.body.innerText,
                            spaces: [...document.querySelectorAll(".space-card")].map(row => ({
                                href: row.querySelector("a.hub-launch")?.getAttribute("href"),
                                name: row.querySelector(".hub-name")?.textContent.trim(),
                            })),
                            createEnabled: !!document.querySelector("[data-spaces-sheet] button[data-new-space]:not(:disabled)"),
                            // The Hub shows once its stylesheets load; until
                            // then its text is hidden from innerText.
                            styled: !document.querySelector(".hub-page[data-styling]"),
                        };
                        "#,
                        vec![],
                    )
                    .await?;
                last = snapshot.json().clone();
                // The roster can render before branch-defined controls
                // upgrade. A populated Hub must also be ready to create.
                if last["spaces"]
                    .as_array()
                    .is_some_and(|spaces| !spaces.is_empty())
                    && last["createEnabled"] == true
                    && last["styled"] == true
                {
                    return Ok(last);
                }
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for the populated, interactive Hub: {last}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub(crate) async fn wait_for_complete_generation(
        driver: &WebDriver,
        generation: &GenerationContract,
        expected_documents: Option<u64>,
        obsolete_build: Option<&str>,
    ) -> Result<Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        loop {
            let state = wait_for_mounted_build(driver, &generation.build).await?;
            let cache_names = state["cacheNames"].as_array();
            let has_cache = |expected: &str| {
                cache_names.is_some_and(|names| names.iter().any(|name| name == expected))
            };
            let obsolete_pruned = obsolete_build.is_none_or(|build| {
                cache_names.is_some_and(|names| {
                    names.iter().all(|name| {
                        !name
                            .as_str()
                            .is_some_and(|name| cache_belongs_to_build(name, build))
                    })
                })
            });
            let documents_ready = expected_documents
                .is_none_or(|expected| state["documents"].as_u64() == Some(expected));
            if state["health"]["worker"] == "ok"
                && state["health"]["workerWasm"] == generation.worker_wasm
                && state["generationMarker"]["build"] == generation.build
                && state["generationMarker"]["state"] == "adopted"
                && has_cache(&format!("TONK_SHELL_{}", generation.build))
                && has_cache(&format!("TONK_WORKER_{}", generation.build))
                && has_cache(&format!("TONK_GENERATION_{}", generation.build))
                && documents_ready
                && obsolete_pruned
            {
                return Ok(state);
            }
            if let Some(expected) = expected_documents
                && state["documents"]
                    .as_u64()
                    .is_some_and(|actual| actual > expected)
            {
                return Err(anyhow!(
                    "document count exceeded {expected} while waiting for complete generation {}: {state}",
                    generation.build
                ));
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for complete generation {} with documents={expected_documents:?} and obsolete build {obsolete_build:?} pruned: {state}",
                generation.build
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn fetched_asset_digests(
        driver: &WebDriver,
        expected: &BTreeMap<String, String>,
    ) -> Result<Value> {
        let paths = expected.keys().cloned().collect::<Vec<_>>();
        let result = driver
            .execute_async(
                r#"
                const paths = arguments[0];
                const done = arguments[arguments.length - 1];
                (async () => {
                    const digests = {};
                    for (const path of paths) {
                        const response = await fetch(path);
                        if (!response.ok) throw new Error(`${path}: HTTP ${response.status}`);
                        const bytes = await response.arrayBuffer();
                        const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
                        digests[path] = Array.from(hash, byte => byte.toString(16).padStart(2, "0")).join("");
                    }
                    done({ digests });
                })().catch(error => done({ error: String(error) }));
                "#,
                vec![serde_json::to_value(paths)?],
            )
            .await?;
        ensure!(
            result.json()["digests"] == serde_json::to_value(expected)?,
            "generation asset digests were incoherent: expected={expected:?} actual={}",
            result.json()
        );
        Ok(result.json().clone())
    }

    pub(crate) async fn cached_profile_library_digest(
        driver: &WebDriver,
        generation: &GenerationContract,
    ) -> Result<String> {
        let result = driver
            .execute_async(
                r#"
                const build = arguments[0];
                const done = arguments[arguments.length - 1];
                (async () => {
                    const cacheName = `TONK_SHELL_${build}`;
                    const cache = await caches.open(cacheName);
                    const keys = await cache.keys();
                    const request = keys.find(key =>
                        new URL(key.url).pathname === "/library/profile.clj"
                    );
                    const response = request ? await cache.match(request) : null;
                    if (!response) {
                        done({
                            error: "profile library missing from generation cache",
                            cacheName,
                            cacheNames: await caches.keys(),
                            keys: keys.map(key => key.url),
                        });
                        return;
                    }
                    const bytes = await response.arrayBuffer();
                    const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
                    done(Array.from(hash, byte => byte.toString(16).padStart(2, "0")).join(""));
                })().catch(error => done({ error: String(error) }));
                "#,
                vec![generation.build.clone().into()],
            )
            .await?;
        let digest = result
            .json()
            .as_str()
            .ok_or_else(|| anyhow!("profile-library cache digest failed: {}", result.json()))?;
        ensure!(
            digest == generation.profile_library,
            "profile-library cache digest mismatch: expected={} actual={digest}",
            generation.profile_library
        );
        Ok(digest.to_owned())
    }

    async fn opaque_origin_build_probe(driver: &WebDriver, build: &str) -> Result<Value> {
        let result = driver
            .execute_async(
                r#"
                const build = arguments[0];
                const done = arguments[arguments.length - 1];
                const token = `tonk-cors-${crypto.randomUUID()}`;
                const iframe = document.createElement("iframe");
                iframe.setAttribute("sandbox", "allow-scripts");
                const finish = value => {
                    window.removeEventListener("message", receive);
                    iframe.remove();
                    done(value);
                };
                const timeout = setTimeout(
                    () => finish({ error: "opaque relay timed out" }),
                    10000,
                );
                const receive = async event => {
                    if (event.source !== iframe.contentWindow || event.data?.token !== token) return;
                    if (event.data.type === "request") {
                        try {
                            // A sandboxed opaque document is not a service-
                            // worker client in Chrome. Mirror the production
                            // portal boundary: the trusted parent performs the
                            // authorized fetch and stamps immutable provenance.
                            const response = await fetch("/api/health");
                            iframe.contentWindow.postMessage({
                                token,
                                type: "result",
                                status: response.status,
                                body: await response.json(),
                            }, "*");
                        } catch (error) {
                            iframe.contentWindow.postMessage({
                                token,
                                type: "result",
                                error: String(error),
                            }, "*");
                        }
                        return;
                    }
                    if (event.data.type === "outcome") {
                        clearTimeout(timeout);
                        finish({ ...event.data, opaqueOrigin: event.origin === "null" });
                    }
                };
                window.addEventListener("message", receive);
                iframe.srcdoc = `<script>
                    addEventListener("message", event => {
                        if (event.data?.token !== ${JSON.stringify(token)} || event.data?.type !== "result") return;
                        parent.postMessage({ ...event.data, type: "outcome" }, "*");
                    });
                    parent.postMessage({ token: ${JSON.stringify(token)}, type: "request" }, "*");
                <\/script>`;
                document.body.appendChild(iframe);
                "#,
                vec![build.into()],
            )
            .await?;
        ensure!(
            result.json()["opaqueOrigin"] == true
                && result.json()["status"] == 200
                && result.json()["body"]["build"] == build,
            "opaque relay did not preserve trusted build provenance: {}",
            result.json()
        );
        Ok(result.json().clone())
    }

    #[dialog_common::test]
    async fn profile_library_reconciles_across_a_persisted_worker_upgrade(
        env: TestEnvironment,
    ) -> Result<()> {
        let (generation_a, generation_b) = prepare_profile_library_generations(&env)?;
        let driver = env.driver().await?;
        wait_for_complete_generation(&driver, &generation_a, None, None).await?;
        create_state_sentinels(&driver).await?;
        // A fresh profile has no spaces; give the upgrade a persisted roster to preserve.
        crate::account_flow::tests::create_space(&driver, "Upgrade fixture").await?;

        driver.goto(env.tonk_web.as_str()).await?;
        let historical = wait_for_hub_snapshot(&driver).await?;
        ensure!(
            historical["text"]
                .as_str()
                .is_some_and(|text| text.contains("no spaces yet")),
            "generation A did not render the historical profile facet: {historical}"
        );
        let spaces = historical["spaces"].clone();

        promote_second_generation(&env)?;
        driver.enter_default_frame().await?;
        driver.refresh().await?;
        let current =
            wait_for_complete_generation(&driver, &generation_b, None, Some(&generation_a.build))
                .await?;
        let current_started_at = current["health"]["startedAt"]
            .as_u64()
            .context("the current worker reported no start time")?;

        driver.goto(env.tonk_web.as_str()).await?;
        let repaired = wait_for_hub_snapshot(&driver).await?;
        ensure!(
            repaired["text"]
                .as_str()
                .is_some_and(|text| !text.contains("no spaces yet")),
            "generation B retained the obsolete profile facet: {repaired}"
        );
        ensure!(repaired["createEnabled"] == true, "{repaired}");
        ensure!(
            repaired["spaces"] == spaces,
            "the worker update changed the persisted space roster: before={spaces} after={repaired}"
        );

        let hub = driver.window().await?;
        driver
            .find(By::Css(".space-card .hub-toggle"))
            .await?
            .click()
            .await?;
        driver
            .find(By::Css(".space-card a.hub-launch"))
            .await?
            .click()
            .await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(tab) = driver.windows().await?.into_iter().find(|tab| *tab != hub) {
                driver.switch_to_window(tab).await?;
                if driver.current_url().await?.path() == spaces[0]["href"].as_str().unwrap_or("") {
                    break;
                }
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "the retained space did not open in a new tab"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        driver.close_window().await?;
        driver.switch_to_window(hub).await?;

        driver.goto(env.tonk_web.join("settings")?.as_str()).await?;
        wait_for_guest_selector(&driver, "account-settings").await?;
        driver.enter_default_frame().await?;

        let devtools = ChromeDevTools::new(driver.handle.clone());
        devtools.execute_cdp("Network.enable").await?;
        devtools.execute_cdp("ServiceWorker.enable").await?;
        devtools
            .execute_cdp_with_params(
                "Network.emulateNetworkConditions",
                serde_json::json!({
                    "offline": true,
                    "latency": 0,
                    "downloadThroughput": 0,
                    "uploadThroughput": 0,
                }),
            )
            .await?;
        devtools.execute_cdp("ServiceWorker.stopAllWorkers").await?;
        let offline_result: Result<u64> = async {
            driver.refresh().await?;
            let restarted = wait_for_worker_started_at(&driver, Some(current_started_at)).await?;
            wait_for_mounted_worker(&driver, restarted).await?;
            driver.goto(env.tonk_web.as_str()).await?;
            let offline = wait_for_hub_snapshot(&driver).await?;
            ensure!(offline["spaces"] == spaces, "{offline}");
            ensure!(
                offline["text"]
                    .as_str()
                    .is_some_and(|text| !text.contains("no spaces yet")),
                "the offline worker restart lost the repaired facet: {offline}"
            );
            Ok(restarted)
        }
        .await;
        devtools
            .execute_cdp_with_params(
                "Network.emulateNetworkConditions",
                serde_json::json!({
                    "offline": false,
                    "latency": 0,
                    "downloadThroughput": -1,
                    "uploadThroughput": -1,
                }),
            )
            .await?;
        let restarted = offline_result?;

        driver.enter_default_frame().await?;
        driver.refresh().await?;
        wait_for_mounted_worker(&driver, restarted).await?;
        driver.goto(env.tonk_web.as_str()).await?;
        let reconnected = wait_for_hub_snapshot(&driver).await?;
        ensure!(reconnected["spaces"] == spaces, "{reconnected}");
        ensure!(
            reconnected["text"]
                .as_str()
                .is_some_and(|text| !text.contains("no spaces yet")),
            "the reconnected sweep did not preserve the repaired facet: {reconnected}"
        );

        driver.enter_default_frame().await?;
        let sentinels = state_sentinels(&driver).await?;
        ensure!(sentinels["indexedDb"] == "preserved", "{sentinels}");
        ensure!(sentinels["cache"] == "preserved", "{sentinels}");

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_adopts_a_complete_second_generation_without_mixing_assets(
        env: TestEnvironment,
    ) -> Result<()> {
        let (generation_a, generation_b) = prepare_second_generation(&env)?;
        let driver = env.driver().await?;
        let build_a = &generation_a.build;
        let build_b = &generation_b.build;
        let initial = wait_for_complete_generation(&driver, &generation_a, None, None).await?;
        assert_eq!(
            initial["health"]["build"].as_str(),
            Some(build_a.as_str()),
            "{initial}"
        );
        assert_eq!(
            initial["health"]["workerWasm"].as_str(),
            Some(generation_a.worker_wasm.as_str()),
            "{initial}"
        );
        fetched_asset_digests(&driver, &generation_a.probes).await?;
        create_state_sentinels(&driver).await?;
        promote_second_generation(&env)?;
        // An ordinary warm load mounts A immediately while its update check
        // discovers B in the background. B activates automatically, and the
        // update-aware A document performs one guarded alignment reload.
        driver.refresh().await?;
        let state =
            wait_for_complete_generation(&driver, &generation_b, Some(3), Some(build_a)).await?;
        assert_eq!(state["controlled"], true, "{state}");
        assert_eq!(state["active"], "activated", "{state}");
        assert!(state["installing"].is_null(), "{state}");
        assert!(state["waiting"].is_null(), "{state}");
        assert_eq!(state["mounted"], true, "{state}");
        assert_eq!(state["documents"], 3, "{state}");
        assert_eq!(state["roots"]["1"], true, "{state}");
        assert_eq!(state["roots"]["2"], true, "{state}");
        assert_eq!(state["roots"]["3"], true, "{state}");
        assert_eq!(
            state["health"]["workerWasm"].as_str(),
            Some(generation_b.worker_wasm.as_str()),
            "{state}"
        );
        assert!(state["guard"].is_null(), "{state}");
        assert!(state["evictionGuard"].is_null(), "{state}");
        assert!(
            state["cacheNames"]
                .as_array()
                .is_some_and(|names| names.iter().all(|name| !name
                    .as_str()
                    .is_some_and(|name| cache_belongs_to_build(name, build_a)))),
            "the incumbent lifecycle caches must be pruned: {state}"
        );
        assert!(
            state["cacheNames"].as_array().is_some_and(|names| names
                .iter()
                .any(|name| name == &format!("TONK_SHELL_{build_b}"))),
            "the successor generation cache must be complete: {state}"
        );
        fetched_asset_digests(&driver, &generation_b.probes).await?;

        let sentinels = state_sentinels(&driver).await?;
        assert_eq!(sentinels["indexedDb"], "preserved", "{sentinels}");
        assert_eq!(sentinels["cache"], "preserved", "{sentinels}");

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_reloads_every_update_aware_tab_after_controller_replacement(
        env: TestEnvironment,
    ) -> Result<()> {
        let (generation_a, generation_b) = prepare_second_generation(&env)?;
        let driver = env.driver().await?;
        let first_tab = driver.window().await?;
        wait_for_complete_generation(&driver, &generation_a, None, None).await?;
        create_state_sentinels(&driver).await?;

        let second_tab = driver.new_tab().await?;
        driver.switch_to_window(second_tab.clone()).await?;
        driver.goto(env.tonk_web.as_str()).await?;
        wait_for_mounted_build(&driver, &generation_a.build).await?;

        promote_second_generation(&env)?;
        driver.switch_to_window(first_tab.clone()).await?;
        driver.refresh().await?;
        let first =
            wait_for_complete_generation(&driver, &generation_b, None, Some(&generation_a.build))
                .await?;
        let first_documents = first["documents"]
            .as_u64()
            .context("the first tab reported no document count")?;
        assert!(
            matches!(first_documents, 2 | 3),
            "the first tab must mount B directly or after one alignment reload: {first}"
        );
        assert_eq!(first["roots"]["1"], true, "{first}");
        assert_eq!(first["roots"]["2"], true, "{first}");
        if first_documents == 3 {
            assert_eq!(first["roots"]["3"], true, "{first}");
        }

        driver.switch_to_window(second_tab).await?;
        let second = wait_for_complete_generation(
            &driver,
            &generation_b,
            Some(2),
            Some(&generation_a.build),
        )
        .await?;
        assert_eq!(second["documents"], 2, "{second}");
        assert_eq!(second["roots"]["1"], true, "{second}");
        assert_eq!(second["roots"]["2"], true, "{second}");
        assert!(second["guard"].is_null(), "{second}");
        assert!(second["evictionGuard"].is_null(), "{second}");
        assert!(
            second["cacheNames"]
                .as_array()
                .is_some_and(|names| names.iter().all(|name| !name
                    .as_str()
                    .is_some_and(|name| cache_belongs_to_build(name, &generation_a.build)))),
            "the incumbent lifecycle caches must be pruned: {second}"
        );
        fetched_asset_digests(&driver, &generation_b.probes).await?;
        let sentinels = state_sentinels(&driver).await?;
        assert_eq!(sentinels["indexedDb"], "preserved", "{sentinels}");
        assert_eq!(sentinels["cache"], "preserved", "{sentinels}");

        driver.switch_to_window(first_tab).await?;
        let first_after = wait_for_mounted_build(&driver, &generation_b.build).await?;
        assert_eq!(first_after["documents"], first_documents, "{first_after}");
        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_recovers_an_evicted_root_into_the_current_generation(
        env: TestEnvironment,
    ) -> Result<()> {
        let (generation_a, generation_b) = prepare_second_generation(&env)?;
        let driver = env.driver().await?;
        wait_for_complete_generation(&driver, &generation_a, None, None).await?;
        create_state_sentinels(&driver).await?;
        let removed = driver
            .execute_async(
                r#"
                const cacheName = arguments[0];
                const done = arguments[arguments.length - 1];
                caches.open(cacheName)
                    .then(cache => cache.delete("/"))
                    .then(removed => done({ removed }))
                    .catch(error => done({ error: String(error) }));
                "#,
                vec![format!("TONK_SHELL_{}", generation_a.build).into()],
            )
            .await?;
        ensure!(
            removed.json()["removed"] == true,
            "root eviction failed: {removed:?}"
        );

        promote_second_generation(&env)?;
        driver.refresh().await?;
        let state = wait_for_complete_generation(
            &driver,
            &generation_b,
            Some(2),
            Some(&generation_a.build),
        )
        .await?;
        assert_eq!(state["documents"], 2, "{state}");
        assert_eq!(state["roots"]["1"], true, "{state}");
        assert_eq!(state["roots"]["2"], true, "{state}");
        assert!(state["guard"].is_null(), "{state}");
        assert!(state["evictionGuard"].is_null(), "{state}");
        assert!(
            state["cacheNames"]
                .as_array()
                .is_some_and(|names| names.iter().all(|name| !name
                    .as_str()
                    .is_some_and(|name| cache_belongs_to_build(name, &generation_a.build)))),
            "the evicted incumbent lifecycle caches must be pruned: {state}"
        );
        fetched_asset_digests(&driver, &generation_b.probes).await?;
        let sentinels = state_sentinels(&driver).await?;
        assert_eq!(sentinels["indexedDb"], "preserved", "{sentinels}");
        assert_eq!(sentinels["cache"], "preserved", "{sentinels}");

        driver.quit().await?;
        Ok(())
    }

    /// Minimal HTTP/1.1 static server over `root` with a live bytes-per-second
    /// throttle (`0` = unthrottled) so both page and service-worker fetches see
    /// the same slow link.
    async fn spawn_throttled_static_server(
        root: std::path::PathBuf,
        bytes_per_sec: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> Result<(u16, tokio::task::JoinHandle<()>)> {
        use std::sync::atomic::Ordering;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let handle = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let root = root.clone();
                let bytes_per_sec = bytes_per_sec.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let request = String::from_utf8_lossy(&buf[..n]);
                    let mut parts = request
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let raw_target = parts.next().unwrap_or("/");
                    if method != "GET" && method != "HEAD" {
                        let _ = stream
                            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
                            .await;
                        return;
                    }
                    let path_only = raw_target.split('?').next().unwrap_or("/");
                    let rel = path_only.trim_start_matches('/');
                    let mut file_path = if rel.is_empty() {
                        root.join("index.html")
                    } else {
                        root.join(rel)
                    };
                    if file_path.is_dir() {
                        file_path = file_path.join("index.html");
                    }
                    let Ok(body) = std::fs::read(&file_path) else {
                        let _ = stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
                            .await;
                        return;
                    };
                    let content_type = match file_path.extension().and_then(|ext| ext.to_str()) {
                        Some("html") => "text/html; charset=utf-8",
                        Some("js" | "mjs") => "application/javascript; charset=utf-8",
                        Some("css") => "text/css; charset=utf-8",
                        Some("wasm") => "application/wasm",
                        Some("json") => "application/json; charset=utf-8",
                        Some("svg") => "image/svg+xml",
                        Some("png") => "image/png",
                        Some("woff2") => "font/woff2",
                        Some("otf") => "font/otf",
                        Some("ttf") => "font/ttf",
                        Some("clj" | "yaml") => "text/plain; charset=utf-8",
                        _ => "application/octet-stream",
                    };
                    let no_store = matches!(
                        file_path.file_name().and_then(|name| name.to_str()),
                        Some(
                            "service_worker.js"
                                | "asset-manifest.json"
                                | "index.html"
                                | "version.json"
                        )
                    );
                    let cache_header = if no_store {
                        "Cache-Control: no-store\r\n"
                    } else {
                        ""
                    };
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{cache_header}Connection: close\r\n\r\n",
                        body.len()
                    );
                    if stream.write_all(header.as_bytes()).await.is_err() || method == "HEAD" {
                        return;
                    }
                    let bps = bytes_per_sec.load(Ordering::Relaxed);
                    if bps == 0 {
                        let _ = stream.write_all(&body).await;
                        return;
                    }
                    let chunk_size = (bps / 10).max(16_384);
                    for chunk in body.chunks(chunk_size) {
                        if stream.write_all(chunk).await.is_err() {
                            return;
                        }
                        let bps_now = bytes_per_sec.load(Ordering::Relaxed);
                        if bps_now > 0 {
                            let delay_ms = ((chunk.len() as u64) * 1000).div_ceil(bps_now as u64);
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        }
                    }
                });
            }
        });
        Ok((port, handle))
    }

    #[dialog_common::test]
    async fn it_recovers_from_a_deploy_during_first_visit(env: TestEnvironment) -> Result<()> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let generation_a_dir = env.deployment_root.join("generation-a");
        let generation_b_dir = env.deployment_root.join("generation-b");
        instrument_generation_documents(&generation_a_dir)?;
        stamp_generation(&generation_a_dir)?;
        let generation_a = generation_contract(&generation_a_dir)?;

        copy_artifact_tree(&generation_a_dir, &generation_b_dir)?;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(generation_b_dir.join("index.html"))?,
            "<!-- first-visit deploy b -->"
        )?;
        stamp_generation(&generation_b_dir)?;
        let generation_b = generation_contract(&generation_b_dir)?;
        ensure!(
            generation_a.build != generation_b.build,
            "A and B must have distinct build ids"
        );

        let bytes_per_sec = Arc::new(AtomicUsize::new(0));
        let (port, server_handle) = spawn_throttled_static_server(
            env.deployment_root.join("current"),
            bytes_per_sec.clone(),
        )
        .await?;
        let origin = format!("http://localhost:{port}/");

        let driver = env.driver().await?;
        let test_result: Result<()> = async {
            driver.goto(&origin).await?;

            // Wait only for first-visit bootstrap control: generation A has
            // pinned its runtime wasm (`TONK_RUNTIME_A`) and has not adopted an
            // offline shell (`TONK_SHELL_A`) yet.
            let runtime_a = format!("TONK_RUNTIME_{}", generation_a.build);
            let shell_a = format!("TONK_SHELL_{}", generation_a.build);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            loop {
                let state = driver
                    .execute_async(
                        r#"
                        const done = arguments[arguments.length - 1];
                        caches.keys()
                            .then(cacheNames => done({
                                controlled: !!navigator.serviceWorker.controller,
                                cacheNames,
                            }))
                            .catch(error => done({ error: String(error) }));
                        "#,
                        vec![],
                    )
                    .await?
                    .json()
                    .clone();
                let caches = state["cacheNames"].as_array();
                if state["controlled"] == true
                    && caches.is_some_and(|names| {
                        names.iter().any(|name| name.as_str() == Some(runtime_a.as_str()))
                    })
                {
                    ensure!(
                        caches.is_some_and(|names| {
                            names.iter().all(|name| name.as_str() != Some(shell_a.as_str()))
                        }),
                        "expected first-visit incumbent without an adopted shell: {state}"
                    );
                    break;
                }
                ensure!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for first-visit bootstrap control: {state}"
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
            }

            // A deploy lands before generation A adopts its offline graph, on a
            // slow link (1.6 Mbit/s = 200 KB/s, matching #2805) where
            // downloading the full offline graph during install exceeds the
            // recovery page's 30 s stall timeout.
            promote_second_generation(&env)?;
            bytes_per_sec.store(200_000, Ordering::Relaxed);
            driver.refresh().await?;

            let recovery_deadline = tokio::time::Instant::now() + Duration::from_secs(45);
            loop {
                let state = driver
                    .execute(
                        r##"
                        return {
                            documentBuild: document.querySelector('meta[name="tonk-worker-build"]')?.content || null,
                            controlled: !!navigator.serviceWorker.controller,
                            mounted: !!document.querySelector("#tonk-root, tonk-site, tonk-account, tonk-activate"),
                            text: (document.body?.innerText || "").slice(0, 200),
                        };
                        "##,
                        vec![],
                    )
                    .await?
                    .json()
                    .clone();
                if state["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("could not switch to a complete current version"))
                {
                    return Err(anyhow!(
                        "reload got stuck on eviction recovery failure: {state}"
                    ));
                }
                if state["documentBuild"].as_str() == Some(generation_b.build.as_str())
                    && state["controlled"] == true
                    && state["mounted"] == true
                {
                    break;
                }
                ensure!(
                    tokio::time::Instant::now() < recovery_deadline,
                    "timed out waiting for generation B after reload: {state}"
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
            }

            // Release the throttle and confirm generation B completes its
            // offline graph and prunes generation A.
            bytes_per_sec.store(0, Ordering::Relaxed);
            wait_for_complete_generation(
                &driver,
                &generation_b,
                None,
                Some(&generation_a.build),
            )
            .await?;
            Ok(())
        }
        .await;

        server_handle.abort();
        let quit_result = driver.quit().await;
        test_result?;
        quit_result?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_relays_build_provenance_to_an_opaque_child(env: TestEnvironment) -> Result<()> {
        let driver = env.driver().await?;
        let build = worker_build_id(&env.service_worker_script)?;
        wait_for_mounted_build(&driver, &build).await?;
        opaque_origin_build_probe(&driver, &build).await?;
        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_releases_incumbent_streams_for_an_automatic_successor(
        env: TestEnvironment,
    ) -> Result<()> {
        let (generation_a, generation_b) = prepare_second_generation(&env)?;
        let driver = env.driver().await?;
        wait_for_complete_generation(&driver, &generation_a, None, None).await?;
        let build_b = generation_b.build;

        let query = tonk_worker::helpers::named_concept_wire_query();
        let opened = driver
            .execute_async(
                r#"
                const query = arguments[0];
                const done = arguments[arguments.length - 1];
                (async () => {
                    const queryResponse = await fetch("/api/repository/profile:tonk/branch/main/query", {
                        method: "POST",
                        headers: {
                            "content-type": "application/json",
                            "accept": "text/event-stream",
                        },
                        body: JSON.stringify(query),
                    });
                    const queryReader = queryResponse.body.getReader();
                    const first = await queryReader.read();
                    const lspResponse = await fetch("/api/language-server", {
                        headers: { "accept": "text/event-stream" },
                    });
                    const lspReader = lspResponse.body.getReader();
                    globalThis.__tonkRetirementStreams = { queryReader, lspReader };
                    done({
                        queryStatus: queryResponse.status,
                        queryFirstDone: first.done,
                        lspStatus: lspResponse.status,
                    });
                })().catch(error => done({ error: String(error) }));
                "#,
                vec![query.clone()],
            )
            .await?;
        ensure!(
            opened.json()["queryStatus"] == 200
                && opened.json()["queryFirstDone"] == false
                && opened.json()["lspStatus"] == 200,
            "failed to open incumbent query/LSP streams: {}",
            opened.json()
        );

        promote_second_generation(&env)?;
        // The warm load drives automatic activation. Reaching mounted B proves
        // the incumbent streams did not pin A during the handoff.
        driver.refresh().await?;
        wait_for_mounted_build(&driver, &build_b).await?;
        let successor = driver
            .execute_async(
                r#"
                const query = arguments[0];
                const done = arguments[arguments.length - 1];
                const open = async (url, init) => {
                    const response = await fetch(url, init);
                    const status = response.status;
                    const type = response.headers.get("content-type");
                    await response.body.cancel();
                    return { status, type };
                };
                Promise.all([
                    open("/api/repository/profile:tonk/branch/main/query", {
                        method: "POST",
                        headers: {
                            "content-type": "application/json",
                            "accept": "text/event-stream",
                        },
                        body: JSON.stringify(query),
                    }),
                    open("/api/language-server", {
                        headers: { "accept": "text/event-stream" },
                    }),
                ]).then(([query, lsp]) => done({ query, lsp }))
                  .catch(error => done({ error: String(error) }));
                "#,
                vec![query],
            )
            .await?;
        assert_eq!(successor.json()["query"]["status"], 200, "{successor:?}");
        assert_eq!(successor.json()["lsp"]["status"], 200, "{successor:?}");

        driver.quit().await?;
        Ok(())
    }

    /// Chrome activates a `skipWaiting` successor only once the outgoing
    /// worker has no pending events. A busy incumbent page (the boot
    /// `connectivity` nudge, steady asset traffic) used to leave a deferred
    /// offline fill on the incumbent's `waitUntil` for up to a minute, holding
    /// the installed successor out of activation that whole time. Steady data
    /// traffic did the same: every request scheduled a debounced sync drain on
    /// its `waitUntil`, even on a retiring worker that would refuse it.
    #[dialog_common::test]
    async fn it_activates_a_successor_while_the_incumbent_page_is_busy(
        env: TestEnvironment,
    ) -> Result<()> {
        let (generation_a, generation_b) = prepare_second_generation(&env)?;
        let driver = env.driver().await?;
        wait_for_complete_generation(&driver, &generation_a, None, None).await?;
        // A returning visit: only a document that loaded under a controller
        // performs the alignment reload onto a successor.
        driver.refresh().await?;
        wait_for_mounted_build(&driver, &generation_a.build).await?;
        let asset = generation_a
            .probes
            .keys()
            .find(|path| path.as_str() != "/")
            .cloned()
            .context("generation A exposes no static asset probe")?;
        let query = tonk_worker::helpers::named_concept_wire_query();

        promote_second_generation(&env)?;
        let started = driver
            .execute_async(
                r#"
                const [asset, query] = arguments;
                const done = arguments[arguments.length - 1];
                (async () => {
                    const key = "tonk:test:successor-states";
                    const record = state => {
                        const states = JSON.parse(sessionStorage.getItem(key) || "{}");
                        states[state] ??= Date.now();
                        sessionStorage.setItem(key, JSON.stringify(states));
                    };
                    const registration = await navigator.serviceWorker.getRegistration();
                    // The ordinary work of a live incumbent page. The busy
                    // loop ends with the document's alignment reload.
                    navigator.serviceWorker.controller.postMessage({ type: "connectivity" });
                    const profiles = await (await fetch("/api/profiles")).json();
                    const queryUrl = `/api/repository/profile:tonk/branch/${profiles.active}/query`;
                    (async () => {
                        for (;;) {
                            try { await (await fetch(asset)).arrayBuffer(); } catch {}
                            try {
                                await (await fetch(queryUrl, {
                                    method: "POST",
                                    headers: { "content-type": "application/json" },
                                    body: JSON.stringify(query),
                                })).text();
                            } catch {}
                            await new Promise(resolve => setTimeout(resolve, 250));
                        }
                    })();
                    registration.addEventListener("updatefound", () => {
                        const incoming = registration.installing;
                        const observe = () => record(incoming.state);
                        incoming.addEventListener("statechange", observe);
                        observe();
                    }, { once: true });
                    // Chrome settles update() only once the successor has
                    // installed, which under this traffic can outlast the
                    // script timeout. Start it here; the wait for build B
                    // below polls for the outcome.
                    registration.update().catch(error => record(`update failed: ${error}`));
                    done({ ok: true });
                })().catch(error => done({ error: String(error) }));
                "#,
                vec![asset.into(), query],
            )
            .await?;
        ensure!(
            started.json()["ok"] == true,
            "failed to start the update: {}",
            started.json()
        );

        if let Err(error) = wait_for_mounted_build(&driver, &generation_b.build).await {
            let states = driver
                .execute(
                    r#"return {
                        states: JSON.parse(sessionStorage.getItem("tonk:test:successor-states") || "{}"),
                        controller: navigator.serviceWorker.controller?.scriptURL || null,
                    };"#,
                    vec![],
                )
                .await
                .map(|value| value.json().clone())
                .unwrap_or(Value::Null);
            let health = worker_health(&driver).await.unwrap_or(Value::Null);
            return Err(error.context(format!("successor={states}, health={health}")));
        }
        let states = driver
            .execute(
                r#"return JSON.parse(sessionStorage.getItem("tonk:test:successor-states") || "{}");"#,
                vec![],
            )
            .await?
            .json()
            .clone();
        let installed = states["installed"]
            .as_u64()
            .context(format!("successor never reported installed: {states}"))?;
        let activating = states["activating"]
            .as_u64()
            .context(format!("successor never reported activating: {states}"))?;
        let held = activating.saturating_sub(installed);
        assert!(
            held < 10_000,
            "the installed successor waited {held}ms for the busy incumbent to release it: {states}"
        );

        driver.quit().await?;
        Ok(())
    }

    /// A deploy that changed only worker and guest code keeps the open
    /// document and its running guest: the new worker takes over, the
    /// guest's frame is neither torn down nor rebuilt, and its subscriptions
    /// keep rendering the same data from the new worker. The new guest code
    /// waits for the next time a navigation or a load builds the guest.
    #[dialog_common::test]
    async fn it_keeps_running_guests_when_the_page_is_unchanged(
        env: TestEnvironment,
    ) -> Result<()> {
        let (generation_a, generation_b) = prepare_guest_only_generation(&env)?;
        let driver = env.driver().await?;
        wait_for_complete_generation(&driver, &generation_a, None, None).await?;
        driver.refresh().await?;
        wait_for_mounted_build(&driver, &generation_a.build).await?;
        wait_for_guest_generation(&driver, "A").await?;
        let rendered = settled_guest_text(&driver).await?;
        let documents = |driver: &WebDriver| {
            let driver = driver.clone();
            async move {
                driver.enter_default_frame().await?;
                let count = driver
                    .execute(
                        r#"return Number(sessionStorage.getItem("tonk:test:sw-documents")) || 0;"#,
                        vec![],
                    )
                    .await?;
                anyhow::Ok(count.json().as_u64().unwrap_or(0))
            }
        };
        let before = documents(&driver).await?;
        // Mark the live guest frame, so a rebuilt one is told apart from it.
        driver.enter_default_frame().await?;
        driver
            .execute(
                r#"document.querySelector("tonk-site > iframe").__tonkTestKept = true;"#,
                vec![],
            )
            .await?;

        promote_second_generation(&env)?;
        let started = driver
            .execute_async(
                r#"
                const done = arguments[arguments.length - 1];
                navigator.serviceWorker.getRegistration()
                    .then(registration => registration.update())
                    .then(() => done({ ok: true }))
                    .catch(error => done({ error: String(error) }));
                "#,
                vec![],
            )
            .await?;
        ensure!(
            started.json()["ok"] == true,
            "failed to start the update: {}",
            started.json()
        );

        wait_for_worker_build(&driver, &generation_b.build).await?;

        // The page has adopted the successor once it serves this document.
        driver.enter_default_frame().await?;
        let kept = driver
            .execute(
                r#"return document.querySelector("tonk-site > iframe")?.__tonkTestKept === true;"#,
                vec![],
            )
            .await?;
        assert_eq!(
            kept.json(),
            &Value::Bool(true),
            "the guest frame must not be rebuilt"
        );
        wait_for_guest_generation(&driver, "A").await?;
        assert_eq!(
            documents(&driver).await?,
            before,
            "the document must not reload"
        );
        let guard = driver
            .execute(
                r#"return sessionStorage.getItem("tonk:sw-upgrade-reload");"#,
                vec![],
            )
            .await?;
        assert!(guard.json().is_null(), "no alignment reload was requested");
        // The running guest renders the same live data from the new worker.
        assert_eq!(settled_guest_text(&driver).await?, rendered);

        driver.quit().await?;
        Ok(())
    }

    /// The join failures on the profile's active branch, as the controlling
    /// worker reads them. The failure lives only in that worker's session
    /// overlay.
    async fn join_failures(driver: &WebDriver) -> Result<Value> {
        let result = driver
            .execute_async(
                r#"
                const query = arguments[0];
                const done = arguments[arguments.length - 1];
                (async () => {
                    const profiles = await (await fetch("/api/profiles")).json();
                    const response = await fetch(`/api/repository/profile:tonk/branch/${profiles.active}/query`, {
                        method: "POST",
                        headers: { "content-type": "application/json" },
                        body: JSON.stringify(query),
                    });
                    done({ status: response.status, rows: await response.json() });
                })().catch(error => done({ error: String(error) }));
                "#,
                vec![tonk_worker::helpers::join_failure_wire_query()],
            )
            .await?;
        Ok(result.json().clone())
    }

    async fn wait_for_join_failure(driver: &WebDriver) -> Result<Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let result = join_failures(driver).await?;
            if result["rows"]
                .as_array()
                .is_some_and(|rows| !rows.is_empty())
            {
                return Ok(result);
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for a join failure: {result}"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// A worker's session overlay outlives the worker. A failed join leaves
    /// its failure only in the overlay, and nothing re-derives it when a
    /// worker boots, so the successor answers with it only if the handoff
    /// carried it across.
    #[dialog_common::test]
    async fn it_carries_the_session_overlay_to_a_successor_worker(
        env: TestEnvironment,
    ) -> Result<()> {
        let (generation_a, generation_b) = prepare_guest_only_generation(&env)?;
        let driver = env.driver().await?;
        wait_for_complete_generation(&driver, &generation_a, None, None).await?;

        // Invite-shaped, so the join runs, but its `access` is not base58:
        // the join fails as malformed without touching the network.
        let origin = driver.current_url().await?;
        driver
            .goto(
                origin
                    .join("/join?access=not-a-delegation&remote=https%3A%2F%2Fexample.invalid#not-a-seed")?
                    .as_str(),
            )
            .await?;
        let failed = wait_for_join_failure(&driver).await?;
        // Leave /join, whose view would otherwise re-run the join.
        driver.goto(origin.join("/")?.as_str()).await?;
        wait_for_mounted_build(&driver, &generation_a.build).await?;
        let before = join_failures(&driver).await?;
        assert_eq!(before["rows"], failed["rows"], "{before}");

        promote_second_generation(&env)?;
        let started = driver
            .execute_async(
                r#"
                const done = arguments[arguments.length - 1];
                navigator.serviceWorker.getRegistration()
                    .then(registration => registration.update())
                    .then(() => done({ ok: true }))
                    .catch(error => done({ error: String(error) }));
                "#,
                vec![],
            )
            .await?;
        ensure!(
            started.json()["ok"] == true,
            "failed to start the update: {}",
            started.json()
        );
        // Running guests are kept across a deploy, so the successor shows in
        // the worker's own health, not in a rebuilt guest.
        wait_for_worker_build(&driver, &generation_b.build).await?;
        let health = worker_health(&driver).await?;
        assert_eq!(
            health["body"]["build"].as_str(),
            Some(generation_b.build.as_str()),
            "{health}"
        );

        let after = join_failures(&driver).await?;
        assert_eq!(
            after["rows"], failed["rows"],
            "the successor restored the predecessor's overlay: {after}"
        );

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_keeps_the_active_worker_when_the_load_time_update_check_is_offline(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = env.driver().await?;
        let worker_a = wait_for_worker_started_at(&driver, None).await?;
        create_state_sentinels(&driver).await?;

        let devtools = ChromeDevTools::new(driver.handle.clone());
        devtools.execute_cdp("Network.enable").await?;
        devtools
            .execute_cdp_with_params(
                "Network.emulateNetworkConditions",
                serde_json::json!({
                    "offline": true,
                    "latency": 0,
                    "downloadThroughput": 0,
                    "uploadThroughput": 0,
                }),
            )
            .await?;

        let test_result: Result<()> = async {
            driver.refresh().await?;
            let state = wait_for_mounted_worker(&driver, worker_a).await?;
            ensure!(state["controlled"] == true, "{state}");
            ensure!(state["active"] == "activated", "{state}");
            ensure!(state["installing"].is_null(), "{state}");
            ensure!(state["waiting"].is_null(), "{state}");
            ensure!(state["guard"].is_null(), "{state}");

            let sentinels = state_sentinels(&driver).await?;
            ensure!(sentinels["indexedDb"] == "preserved", "{sentinels}");
            ensure!(sentinels["cache"] == "preserved", "{sentinels}");
            Ok(())
        }
        .await;

        let restore_result = devtools
            .execute_cdp_with_params(
                "Network.emulateNetworkConditions",
                serde_json::json!({
                    "offline": false,
                    "latency": 0,
                    "downloadThroughput": -1,
                    "uploadThroughput": -1,
                }),
            )
            .await;
        let quit_result = driver.quit().await;

        test_result?;
        restore_result?;
        quit_result?;
        Ok(())
    }
}
