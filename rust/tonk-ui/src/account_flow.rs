//! Real-browser account-panel and UI↔CLI roundtrip tests.

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "integration-tests", feature = "web-integration-tests")
))]
pub(crate) mod tests {
    use std::path::PathBuf;
    use std::process::{ExitStatus, Stdio};
    use std::time::Duration;

    use anyhow::{Context, Result, anyhow};
    use tempfile::TempDir;
    use thirtyfour::extensions::cdp::ChromeDevTools;
    use thirtyfour::prelude::*;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::process::{Child, Command};

    use crate::helpers::{TestEnvironment, driver_with_prf, driver_with_prf_authenticator, goto};

    fn assert_prompt_command(prompt: &str, origin: &url::Url, invite: &str) -> Result<()> {
        let loopback = matches!(origin.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        let origin = origin.origin().ascii_serialization();
        let command = if origin != "https://tonk.network" {
            let executable = if loopback {
                "tonk"
            } else {
                "npx --yes @tonk/cli"
            };
            format!("{executable} join --via \"{origin}\" '{invite}'")
        } else {
            format!("npx --yes @tonk/cli join '{invite}'")
        };
        anyhow::ensure!(prompt.contains(&command), "rendered agent prompt: {prompt}");
        if loopback {
            anyhow::ensure!(!prompt.contains("npx --yes @tonk/cli"));
        }
        anyhow::ensure!(!prompt.contains("TONK_CONNECTION_ORIGIN="));
        Ok(())
    }

    #[dialog_common::test]
    async fn it_applies_the_space_theme_only_inside_the_nested_space_view(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = env.driver().await?;
        let key = create_space(&driver, "Theme boundary").await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        let installed = "return !!document.querySelector('[data-tonk-space-css]')";
        assert_eq!(driver.execute(installed, vec![]).await?.json(), false);
        goto(
            &driver,
            env.tonk_web.join(&format!("space/{key}"))?.as_str(),
        )
        .await?;
        wait_for_space_view_displayed(&driver, ".blank-canvas").await?;
        assert_eq!(driver.execute(installed, vec![]).await?.json(), true);
        let fonts = driver
            .execute(
                "const heading = document.body.appendChild(document.createElement('h1'));
             const font = getComputedStyle(heading).fontFamily; heading.remove(); return font;",
                vec![],
            )
            .await?;
        assert!(
            fonts
                .json()
                .as_str()
                .is_some_and(|font| font.contains("Gestalte")),
            "{fonts:?}"
        );
        driver.quit().await?;
        Ok(())
    }

    /// Going home from a space swaps the space chrome for the Hub inside the
    /// same guest frame. The site display must see the route change before
    /// the space chrome nested in it does: otherwise the chrome loses its
    /// row first and re-renders its nested displays against a blank
    /// context, which flashed "Model not found" on the tab-title display.
    /// The blank re-render is checked for directly, since how long the
    /// flash stays up depends on how slow the branch is to poll.
    #[dialog_common::test]
    async fn it_switches_between_a_space_and_the_hub_without_an_absence_flash(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = env.driver().await?;
        create_space(&driver, "Navigation test").await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        wait_for_displayed(&driver, ".space-card .hub-row-line.hub-toggle").await?;

        let origin = driver
            .execute(
                r#"window.__absences = [];
                   const note = (element) => {
                     const state = element.getAttribute && element.getAttribute('data-state');
                     if (state === 'no-model') {
                       window.__absences.push(`no-model ${element.getAttribute('model') || '?'}`);
                     }
                   };
                   new MutationObserver((records) => {
                     for (const record of records) {
                       // A display re-rendered against a blank context: its
                       // routing attributes go from a value to nothing. That
                       // is the render the flash comes from, however briefly
                       // it shows.
                       if (record.type === 'attributes'
                           && record.attributeName !== 'data-state'
                           && record.target.localName === 'tonk-display'
                           && record.oldValue
                           && !record.target.getAttribute(record.attributeName)) {
                         window.__absences.push(
                           `blank ${record.attributeName} on ${record.target.getAttribute('model') || '?'}`);
                       }
                       note(record.target);
                       for (const node of record.addedNodes || []) {
                         if (node.nodeType === 1) {
                           note(node);
                           node.querySelectorAll('[data-state]').forEach(note);
                         }
                       }
                     }
                   }).observe(document, {
                     subtree: true, childList: true,
                     attributes: true, attributeOldValue: true,
                     attributeFilter: ['data-state', 'with', 'entity'],
                   });
                   return performance.timeOrigin;"#,
                Vec::new(),
            )
            .await?
            .json()
            .clone();

        for _ in 0..8 {
            enter_guest(&driver).await?;
            // This checks same-document route transitions. The hub's open
            // action now requests a new tab, so navigate explicitly here.
            driver.execute(
                "window.tonk.navigate(document.querySelector('.space-card .hub-launch').getAttribute('href'))",
                Vec::new(),
            ).await?;
            driver.enter_default_frame().await?;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
            while !driver.current_url().await?.path().starts_with("/space/") {
                anyhow::ensure!(
                    tokio::time::Instant::now() < deadline,
                    "the space row did not open its space"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            enter_space_view(&driver).await?;
            wait_for_displayed(&driver, ".blank-canvas").await?;
            driver.enter_default_frame().await?;
            driver.execute("history.back()", Vec::new()).await?;
            enter_hub(&driver).await?;
            wait_for_displayed(&driver, ".space-card .hub-row-line.hub-toggle").await?;
        }

        enter_guest(&driver).await?;
        let observed = driver
            .execute(
                "return { origin: performance.timeOrigin, absences: window.__absences || null };",
                Vec::new(),
            )
            .await?
            .json()
            .clone();
        anyhow::ensure!(
            observed["origin"] == origin,
            "the guest frame was replaced, so the observer missed the switches: {observed}"
        );
        anyhow::ensure!(
            observed["absences"] == serde_json::json!([]),
            "a display rendered against a blank context while switching: {observed}"
        );

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_opens_the_hub_without_creating_a_welcome_space(env: TestEnvironment) -> Result<()> {
        let driver = env.blank_driver().await?;
        for _ in 0..2 {
            goto(&driver, env.tonk_web.as_str()).await?;
            enter_hub(&driver).await?;
            driver.enter_default_frame().await?;
            assert_eq!(driver.current_url().await?.path(), "/");
            let reply = get_json(&driver, "/api/profile").await?;
            let profile = successful_body("list spaces after a root visit", &reply);
            let profile: tonk_worker::ProfileInfo = serde_json::from_value(profile.clone())?;
            assert!(
                profile.space.is_empty(),
                "root visits must not create spaces"
            );
        }
        driver.quit().await?;
        Ok(())
    }

    const EMAIL: &str = "person@example.com";

    async fn install_account_capture_fixture(driver: &WebDriver) -> Result<()> {
        ChromeDevTools::new(driver.handle.clone())
            .execute_cdp_with_params(
                "Page.addScriptToEvaluateOnNewDocument",
                serde_json::json!({
                    "source": r#"
                        (() => {
                            const read = () => {
                                try { return JSON.parse(sessionStorage.getItem("tonk:test:account-events") || "[]"); }
                                catch { return []; }
                            };
                            let config = null;
                            let superProperties = {};
                            const fixture = {
                                init(_key, next) { config = next; },
                                register(next) { superProperties = { ...superProperties, ...next }; },
                                identify() {},
                                capture(event, properties = {}) {
                                    let payload = {
                                        event,
                                        properties: {
                                            ...superProperties,
                                            ...properties,
                                            $current_url: location.href,
                                            $pathname: location.pathname,
                                            $referrer: document.referrer
                                        }
                                    };
                                    if (config && config.before_send) payload = config.before_send(payload);
                                    if (!payload) return;
                                    const events = read();
                                    events.push({ ...payload, captured_at: Date.now() });
                                    sessionStorage.setItem("tonk:test:account-events", JSON.stringify(events));
                                }
                            };
                            Object.defineProperty(window, "posthog", {
                                configurable: false,
                                get: () => fixture,
                                set: () => {}
                            });
                        })();
                    "#
                }),
            )
            .await?;
        Ok(())
    }

    async fn captured_account_events(driver: &WebDriver) -> Result<Vec<serde_json::Value>> {
        let value = driver
            .execute(
                r#"return JSON.parse(sessionStorage.getItem("tonk:test:account-events") || "[]")
                    .filter(event => event.event === "account_event");"#,
                Vec::new(),
            )
            .await?;
        Ok(serde_json::from_value(value.json().clone())?)
    }

    fn retryable_find_error(error: &thirtyfour::error::WebDriverErrorInner) -> bool {
        matches!(
            error,
            thirtyfour::error::WebDriverErrorInner::NoSuchElement(_)
                | thirtyfour::error::WebDriverErrorInner::StaleElementReference(_)
        )
    }

    fn retryable_element_read_error(error: &thirtyfour::error::WebDriverErrorInner) -> bool {
        // Not interactable is a race too: a menu row before its menu has
        // opened, a control before the display it waits on has resolved.
        matches!(
            error,
            thirtyfour::error::WebDriverErrorInner::NoSuchElement(_)
                | thirtyfour::error::WebDriverErrorInner::StaleElementReference(_)
                | thirtyfour::error::WebDriverErrorInner::ElementNotInteractable(_)
        )
    }

    #[test]
    fn it_only_retries_expected_dom_races() {
        use thirtyfour::error::{WebDriverErrorInfo, WebDriverErrorInner, WebDriverErrorValue};

        let info = |error: &str| WebDriverErrorInfo {
            status: 400,
            error: error.to_string(),
            value: WebDriverErrorValue::new(error.to_string()),
        };

        assert!(retryable_find_error(&WebDriverErrorInner::NoSuchElement(
            info("no such element")
        )));
        assert!(retryable_find_error(
            &WebDriverErrorInner::StaleElementReference(info("stale element reference"))
        ));
        assert!(!retryable_find_error(
            &WebDriverErrorInner::InvalidSelector(info("invalid selector"))
        ));
        assert!(retryable_element_read_error(
            &WebDriverErrorInner::StaleElementReference(info("stale element reference"))
        ));
        assert!(retryable_element_read_error(
            &WebDriverErrorInner::ElementNotInteractable(info("element not interactable"))
        ));
        assert!(retryable_element_read_error(
            &WebDriverErrorInner::NoSuchElement(info("no such element"))
        ));
        assert!(!retryable_element_read_error(
            &WebDriverErrorInner::ElementClickIntercepted(info("element click intercepted"))
        ));
    }

    async fn page_diagnostic_state(driver: &WebDriver) -> serde_json::Value {
        driver
            .execute(
                r##"
                const account = document.querySelector("tonk-account");
                const error = document.querySelector("#account-error");
                const firstSegment = location.pathname.split("/").filter(Boolean)[0] || "";
                const path = ["", "account", "activate", "settings"].includes(firstSegment)
                    ? `/${firstSegment}`
                    : "/<redacted>";
                let controlled = false;
                try { controlled = !!navigator.serviceWorker?.controller; } catch (_) {}
                return {
                    path,
                    addingAccount: new URLSearchParams(location.search).has("add"),
                    ready: document.readyState,
                    controlled,
                    terminalStatus: document.querySelector('[data-terminal-status]')?.textContent || null,
                    terminalPaneHidden: document.querySelector('[data-pane="terminal-link"]')?.hidden,
                    settingsHidden: document.querySelector('[data-settings-view]')?.hidden,
                    accountMode: account?.getAttribute("data-mode") || null,
                    accountBusy: account?.getAttribute("aria-busy") || null,
                    accountError: (error?.textContent || "").slice(0, 500) || null,
                };
                "##,
                vec![],
            )
            .await
            .map(|value| value.json().clone())
            .unwrap_or_else(|_| serde_json::json!({ "webdriverError": "diagnostic query failed" }))
    }

    async fn element(driver: &WebDriver, selector: &str) -> Result<WebElement> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            match driver.find(By::Css(selector.to_string())).await {
                Ok(element) => return Ok(element),
                Err(error)
                    if retryable_find_error(error.as_inner())
                        && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(error) => {
                    if retryable_find_error(error.as_inner()) {
                        let state = page_diagnostic_state(driver).await;
                        return Err(error).with_context(|| {
                            format!("timed out waiting for `{selector}`; page={state}")
                        });
                    }
                    return Err(error).with_context(|| format!("failed to find `{selector}`"));
                }
            }
        }
    }

    /// Click the element `selector` names, re-finding it if the DOM
    /// replaced it in between.
    ///
    /// `element` retries the *find*, but a list that re-renders between
    /// resolving the handle and clicking it invalidates the handle —
    /// WebDriver answers "stale element reference". The profile
    /// switcher does exactly that: activating a profile re-renders the
    /// list the button lives in. Re-finding on staleness is the fix;
    /// sleeping before the click would only make the race rarer.
    async fn click(driver: &WebDriver, selector: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let found = element(driver, selector).await?;
            // A row inside a display is clickable before the display has
            // wired its `on:` bindings; the display marks itself
            // `data-bound` once they are live, and the library's own
            // elements wait on that marker before acting. So does this,
            // for a click that has a binding to reach: the display
            // resolves a click through the nearest `on:` ancestor, and
            // one with none to wire never marks itself.
            let bound = driver
                .execute(
                    "const target = arguments[0];
                     return (async () => {
                     // A fold reveals its children before its clipped edge finishes moving.
                     const fold = target.closest('.hub-fold');
                     if (fold) {
                       const transitions = [];
                       for (let node = fold; node; node = node.parentElement) {
                         if (node.matches('.hub-fold, .hub-fold-in')) transitions.push(...node.getAnimations());
                       }
                       await Promise.allSettled(transitions.map(a => a.finished));
                       target.scrollIntoView({block:'center', inline:'nearest', behavior:'instant'});
                     }
                     // A library element's handlers arrive with its upgrade; the
                     // registry watches each such tag, so one it watches must be
                     // upgraded before a click inside it means anything.
                     for (let node = target; node; node = node.parentElement) {
                       const tag = node.tagName.toLowerCase();
                       if (!tag.includes('-') || !document.querySelector(`tonk-element-watch[data-tag=\"${tag}\"]`)) continue;
                       const definition = customElements.get(tag);
                       if (!definition || !(node instanceof definition)) return false;
                     }
                     let bound = target;
                     while (bound && !bound.getAttributeNames().some((name) => name.startsWith('on:'))) {
                       bound = bound.parentElement;
                     }
                     const display = bound && bound.closest('tonk-display');
                     return !display || display.hasAttribute('data-bound'); })();",
                    vec![found.to_json()?],
                )
                .await?;
            if bound.json().as_bool() != Some(true) {
                if tokio::time::Instant::now() >= deadline {
                    return Err(anyhow!("timed out waiting for `{selector}` to be bound"));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            match found.click().await {
                Ok(()) => return Ok(()),
                Err(error)
                    if retryable_element_read_error(error.as_inner())
                        && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(error) => {
                    let action = if retryable_element_read_error(error.as_inner()) {
                        "timed out clicking"
                    } else {
                        "failed to click"
                    };
                    return Err(error).with_context(|| format!("{action} `{selector}`"));
                }
            }
        }
    }

    async fn wait_for_text(driver: &WebDriver, selector: &str, expected: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut last: String;
        loop {
            match driver.find(By::Css(selector.to_string())).await {
                Ok(found) => match found.text().await {
                    Ok(text) if text == expected => return Ok(()),
                    Ok(text) => last = format!("text was {text:?}"),
                    Err(error) if retryable_element_read_error(error.as_inner()) => {
                        last = error.to_string();
                    }
                    Err(error) => return Err(error).context("failed to read element text"),
                },
                Err(error) if retryable_find_error(error.as_inner()) => {
                    last = error.to_string();
                }
                Err(error) => return Err(error).context("failed to find element for text wait"),
            }
            if tokio::time::Instant::now() >= deadline {
                let state = page_diagnostic_state(driver).await;
                return Err(anyhow!(
                    "timed out waiting for `{selector}` to equal {expected:?}; last={last}; page={state}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn wait_for_value(driver: &WebDriver, selector: &str, expected: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut last: String;
        loop {
            match driver.find(By::Css(selector.to_string())).await {
                Ok(found) => match found.prop("value").await {
                    Ok(value) if value.as_deref() == Some(expected) => return Ok(()),
                    Ok(value) => last = format!("value was {value:?}"),
                    Err(error) if retryable_element_read_error(error.as_inner()) => {
                        last = error.to_string();
                    }
                    Err(error) => return Err(error).context("failed to read element value"),
                },
                Err(error) if retryable_find_error(error.as_inner()) => {
                    last = error.to_string();
                }
                Err(error) => return Err(error).context("failed to find element for value wait"),
            }
            if tokio::time::Instant::now() >= deadline {
                let state = page_diagnostic_state(driver).await;
                return Err(anyhow!(
                    "timed out waiting for `{selector}` value to equal {expected:?}; last={last}; page={state}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn wait_for_text_containing(
        driver: &WebDriver,
        selector: &str,
        expected: &str,
    ) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut last: String;
        loop {
            // The text read is fallible for the same reason the find is:
            // a list that re-renders between the two invalidates the
            // handle ("stale element reference"). Treat that as "not yet"
            // and go round again — propagating it aborts the wait on a
            // race the wait exists to absorb.
            match driver.find(By::Css(selector.to_string())).await {
                Ok(found) => match found.text().await {
                    Ok(text) if text.contains(expected) => return Ok(()),
                    Ok(text) => last = format!("text was {text:?}"),
                    Err(error) if retryable_element_read_error(error.as_inner()) => {
                        last = error.to_string();
                    }
                    Err(error) => return Err(error).context("failed to read element text"),
                },
                Err(error) if retryable_find_error(error.as_inner()) => {
                    last = error.to_string();
                }
                Err(error) => return Err(error).context("failed to find element for text wait"),
            }
            if tokio::time::Instant::now() >= deadline {
                let state = page_diagnostic_state(driver).await;
                return Err(anyhow!(
                    "timed out waiting for `{selector}` to contain {expected:?}; last={last}; page={state}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Wait until `selector`'s text no longer contains `gone` — the shape
    /// a retraction takes in the DOM.
    async fn wait_for_text_without(driver: &WebDriver, selector: &str, gone: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut last: String;
        loop {
            match driver.find(By::Css(selector.to_string())).await {
                Ok(found) => match found.text().await {
                    Ok(text) if !text.contains(gone) => return Ok(()),
                    Ok(text) => last = format!("text was {text:?}"),
                    Err(error) if retryable_element_read_error(error.as_inner()) => {
                        last = error.to_string();
                    }
                    Err(error) => return Err(error).context("failed to read element text"),
                },
                Err(error) if retryable_find_error(error.as_inner()) => {
                    last = error.to_string();
                }
                Err(error) => return Err(error).context("failed to find element for text wait"),
            }
            if tokio::time::Instant::now() >= deadline {
                let state = page_diagnostic_state(driver).await;
                return Err(anyhow!(
                    "timed out waiting for `{selector}` to stop containing {gone:?}; last={last}; page={state}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Enter the opaque Hub frame after first restoring the top browsing
    /// context. Callers that navigate or inspect top-document account UI must
    /// call `enter_default_frame` again first.
    async fn enter_hub(driver: &WebDriver) -> Result<()> {
        enter_guest(driver).await?;
        element(driver, ".hub-page").await?;
        // Dressed, not merely present: the chrome's stylesheet is minted
        // after the views mount, and a row hovered or measured before it
        // lands moves when it does. Every carrier, since the page and the
        // stack each declare their own.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let dressed = driver
                .execute(
                    r#"const links = [...document.querySelectorAll('link[data-tonk-embed]')];
                       return links.length > 0 && links.every((link) => link.sheet && link.sheet.cssRules.length);"#,
                    Vec::new(),
                )
                .await?;
            if dressed.json().as_bool() == Some(true) {
                return Ok(());
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the hub's stylesheet never loaded"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Wait for the view's `with:src` embed to finish resolving.
    ///
    /// `enter_hub` only waits for `.hub-page` to EXIST. Resolving an
    /// embed is two query round-trips that run after the view mounts,
    /// so a read taken the moment the element appears samples an
    /// arbitrary point in that work — usually resolved on a warm
    /// machine, usually not on a cold one. Waiting for the stylesheet
    /// to be loaded rather than for the attribute to be set: the
    /// attribute is set before the browser has fetched the blob, and
    /// what the assertions below read is computed style.
    async fn hub_style_applied(driver: &WebDriver) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let ready = driver
                .execute(
                    r#"const link = document.querySelector('link[data-tonk-embed]');
                       return !!(link && link.sheet && link.sheet.cssRules.length);"#,
                    Vec::new(),
                )
                .await
                .ok()
                .and_then(|ret| ret.json().as_bool());
            if ready == Some(true) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                let state = driver
                    .execute(
                        r#"const link = document.querySelector('link[data-tonk-embed]');
                           return {
                             carriers: document.querySelectorAll('link[data-tonk-embed]').length,
                             minted: document.querySelectorAll('link[data-tonk-embed-src]').length,
                             href: link ? link.getAttribute('href') : null,
                             sheet: !!(link && link.sheet),
                           };"#,
                        Vec::new(),
                    )
                    .await
                    .map(|ret| ret.json().clone())
                    .unwrap_or(serde_json::Value::Null);
                return Err(anyhow!(
                    "the view's embedded stylesheet never applied; state={state}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Enter the sealed guest frame, whatever page it is showing.
    ///
    /// The guest renders at an opaque origin, so `contentDocument` is
    /// unreachable from the top document: reaching its DOM at all means
    /// switching the driver's browsing context to it. Every helper that
    /// touches the bar or a space page goes through here.
    async fn enter_guest(driver: &WebDriver) -> Result<()> {
        driver.enter_default_frame().await?;
        let frame = element(driver, "tonk-site > iframe").await?;
        frame.enter_frame().await?;
        Ok(())
    }

    /// Enter the seeded view inside the space shell's own sealed frame.
    async fn enter_space_view(driver: &WebDriver) -> Result<()> {
        enter_guest(driver).await?;
        let frame = element(driver, "tonk-site > iframe").await?;
        frame.enter_frame().await?;
        Ok(())
    }

    /// Wait for `selector` to be displayed in the space's own view,
    /// entering the view's frames afresh on every look. A frame that is
    /// replaced meanwhile (a guest re-mounting, or the page loading again)
    /// is detached, and searching it would never find what replaced it.
    async fn wait_for_space_view_displayed(
        driver: &WebDriver,
        selector: &str,
    ) -> Result<WebElement> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut last: String;
        loop {
            match enter_space_view(driver).await {
                Ok(()) => match driver.find(By::Css(selector.to_string())).await {
                    Ok(found) if found.is_displayed().await.unwrap_or(false) => return Ok(found),
                    Ok(_) => last = "element was hidden".to_string(),
                    Err(error) => last = error.to_string(),
                },
                Err(error) => last = error.to_string(),
            }
            if tokio::time::Instant::now() >= deadline {
                driver.enter_default_frame().await.ok();
                let state = page_diagnostic_state(driver).await;
                return Err(anyhow!(
                    "timed out waiting for `{selector}` in the space view; last={last}; page={state}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn wait_for_displayed(driver: &WebDriver, selector: &str) -> Result<WebElement> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut last: String;
        loop {
            match driver.find(By::Css(selector.to_string())).await {
                Ok(found) => match found.is_displayed().await {
                    Ok(true) => return Ok(found),
                    Ok(false) => last = "element was hidden".to_string(),
                    Err(error) if retryable_element_read_error(error.as_inner()) => {
                        last = error.to_string();
                    }
                    Err(error) => return Err(error).context("failed to read element visibility"),
                },
                Err(error) if retryable_find_error(error.as_inner()) => {
                    last = error.to_string();
                }
                Err(error) => {
                    return Err(error).context("failed to find element for visibility wait");
                }
            }
            if tokio::time::Instant::now() >= deadline {
                let state = page_diagnostic_state(driver).await;
                return Err(anyhow!(
                    "timed out waiting for `{selector}` to be displayed; last={last}; page={state}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn wait_for_absent(driver: &WebDriver, selector: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            match driver.find_all(By::Css(selector.to_string())).await {
                Ok(found) if found.is_empty() => return Ok(()),
                Ok(_) => {}
                Err(error) if retryable_find_error(error.as_inner()) => {}
                Err(error) => {
                    return Err(error).context("failed to find elements for absence wait");
                }
            }
            if tokio::time::Instant::now() >= deadline {
                let state = page_diagnostic_state(driver).await;
                return Err(anyhow!(
                    "timed out waiting for `{selector}` to disappear; page={state}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn registration_motion_styles(driver: &WebDriver) -> Result<serde_json::Value> {
        driver
            .execute(
                r#"const action = document.querySelector('#tonk-register-action');
                   action.classList.add('wait', 'flash');
                   const read = selector => {
                     const style = getComputedStyle(document.querySelector(selector));
                     return {
                       animation: style.animationName,
                       transition: style.transitionDuration
                     };
                   };
                   return {
                     cluster: read('#tonk-register'),
                     row: read('#tonk-register-email-row'),
                     action: read('#tonk-register-action')
                   };"#,
                Vec::new(),
            )
            .await
            .map(|value| value.json().clone())
            .map_err(Into::into)
    }

    /// The latest activation link the access service captured for `email`.
    async fn activation_link(env: &TestEnvironment, email: &str) -> Result<String> {
        let endpoint = env.access_service.join("_test/emails")?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let inbox: Vec<(String, String)> = reqwest::get(endpoint.clone()).await?.json().await?;
            if let Some((_, link)) = inbox.iter().rev().find(|(to, _)| to == email) {
                return Ok(link.clone());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!(
                    "timed out waiting for an activation email for {email}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Wait until the service worker controls the page.
    ///
    /// Polled from the test side in small steps. The previous shape — one
    /// `execute_async` that resolved on `controllerchange` — was bounded
    /// by chromedriver's script timeout, and a cold CI runner spends
    /// longer than that installing the worker (compiling its wasm is the
    /// long pole), which surfaced as "script timeout" flakes. A poll has
    /// no long-running script to time out. The page's boot path nudges
    /// an already-active worker to claim it, and a boot that wedges is
    /// recovered by the page's own watchdog (index.html) — a reload,
    /// then a reload with caches and workers cleared — so this wait
    /// only has to outlast that ladder.
    async fn wait_for_service_worker(driver: &WebDriver) -> Result<()> {
        // From the TOP page. Inside the sealed guest
        // `navigator.serviceWorker.controller` is null — the frame is at
        // an opaque origin and is not the registration's client — so a
        // caller that had just reached into the bar would wait out the
        // whole deadline on a worker that has been in control the entire
        // time.
        driver.enter_default_frame().await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(150);
        loop {
            let controlled = driver
                .execute(
                    "return !!(navigator.serviceWorker && navigator.serviceWorker.controller);",
                    vec![],
                )
                .await
                .ok()
                .and_then(|ret| ret.json().as_bool());
            if controlled == Some(true) {
                return Ok(());
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the service worker never took control of the page"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Wait until the deferred account work is done: the custody cell
    /// published and nothing left in the queue, with the profile
    /// reading as registered.
    ///
    /// Call with the dashboard as the current page.
    async fn wait_for_backup_done(driver: &WebDriver) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        loop {
            // The custody-cell publish sits in the deferred queue until
            // activation lets it through; the account is backed up once
            // that entry is gone and the profile reads as registered.
            // The probe is also what notices activation on this device
            // and replays the work it deferred, as the settings page's
            // registration read once did on every load.
            let _ = get_json(driver, "/api/customer").await?;
            let pending = get_json(driver, "/api/customer/pending").await?;
            let publishing = pending["body"]
                .as_array()
                .is_some_and(|queue| queue.iter().any(|work| work["kind"] == "publishCustody"));
            let account = get_json(driver, "/api/account").await?;
            let registered = account["body"]["status"] == "registered";
            if !publishing && registered {
                return Ok(());
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the account backup never settled (pending={pending} account={account})"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Raise the registration cluster from the Hub's account trigger.
    ///
    /// The Hub is a sealed guest, so the cluster it asks for is raised by
    /// the TOP page; this returns with the driver back in the top
    /// document, where the cluster lives. Only an unlinked profile's
    /// trigger raises it: a linked one opens the account menu instead.
    async fn raise_cluster_from_hub(driver: &WebDriver, env: &TestEnvironment) -> Result<()> {
        goto(driver, env.tonk_web.as_str()).await?;
        enter_hub(driver).await?;
        wait_for_text_containing(driver, "[data-account-trigger]", "add an account").await?;
        click(driver, "[data-account-trigger]").await?;
        driver.enter_default_frame().await?;
        await_register_dialog(driver).await?;
        Ok(())
    }

    /// Open the Hub's settings page and enter the guest that renders it,
    /// waiting for the account facts to land.
    async fn open_hub_settings(driver: &WebDriver, env: &TestEnvironment) -> Result<()> {
        goto(driver, env.tonk_web.join("settings")?.as_str()).await?;
        enter_hub(driver).await?;
        element(driver, "account-settings").await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let email = element(driver, "[data-settings-email]")
                .await?
                .text()
                .await?;
            if !email.is_empty() && !email.contains("loading") {
                return Ok(());
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the settings page never filled its account facts (email reads {email:?})"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Wait until a profile-changing action has rebuilt the top document.
    async fn wait_for_top_reload(
        driver: &WebDriver,
        before: &serde_json::Value,
        action: &str,
    ) -> Result<()> {
        driver.enter_default_frame().await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            if driver
                .execute("return performance.timeOrigin", Vec::new())
                .await
                .is_ok_and(|current| current.json() != before)
            {
                wait_for_service_worker(driver).await?;
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!("timed out waiting for {action} to reload the page"));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Content-safe state for locating a stalled command ceremony. This says
    /// whether WebAuthn was still pending, failed visibly, or the card had
    /// already gone; it carries no credential, account, or request values.
    async fn custody_consent_diagnostic(driver: &WebDriver) -> serde_json::Value {
        if driver.enter_default_frame().await.is_err() {
            return serde_json::Value::String("could not enter the top document".to_owned());
        }
        driver
            .execute(
                r##"const card = document.querySelector("#tonk-custody-consent");
                   const actions = card?.querySelector("#tonk-custody-actions");
                   const button = card?.querySelector("#tonk-custody-continue");
                   const rect = button ? button.getBoundingClientRect() : null;
                   return {
                     present: !!card,
                     cards: document.querySelectorAll("#tonk-custody-consent").length,
                     anchored: !!card?.hasAttribute("data-anchored"),
                     visibility: card?.firstElementChild ? getComputedStyle(card.firstElementChild).visibility : null,
                     continueRect: rect ? [rect.left, rect.top, rect.width, rect.height].map(Math.round) : null,
                     message: card?.querySelector("#tonk-custody-text")?.textContent?.trim() || null,
                     awaitingChoice: !!actions,
                   };"##,
                vec![],
            )
            .await
            .map(|result| result.json().clone())
            .unwrap_or_else(|error| {
                serde_json::Value::String(format!("could not read consent state: {error}"))
            })
    }

    /// A second browser holding the same passkey: a different device, the
    /// same person.
    ///
    /// The virtual authenticator is per-driver — it is created over CDP on
    /// one browser — so a second driver cannot be handed the first's. What
    /// CDP does allow is reading the credentials out of one authenticator
    /// and adding them to another, which is what a passkey synced through
    /// a platform keychain looks like from the page's side.
    async fn second_device_with_same_passkey(
        env: &TestEnvironment,
        first: &WebDriver,
        first_authenticator: &str,
    ) -> Result<(WebDriver, String)> {
        let source = ChromeDevTools::new(first.handle.clone());
        let credentials = source
            .execute_cdp_with_params(
                "WebAuthn.getCredentials",
                serde_json::json!({ "authenticatorId": first_authenticator }),
            )
            .await?;
        let credentials = credentials["credentials"]
            .as_array()
            .cloned()
            .ok_or_else(|| anyhow!("Chrome omitted the virtual authenticator credentials"))?;
        if credentials.is_empty() {
            return Err(anyhow!(
                "the first device registered no passkey, so there is none to carry over"
            ));
        }

        let (second, authenticator) = driver_with_prf_authenticator(env).await?;
        let devtools = ChromeDevTools::new(second.handle.clone());
        for credential in credentials {
            devtools
                .execute_cdp_with_params(
                    "WebAuthn.addCredential",
                    serde_json::json!({
                        "authenticatorId": authenticator,
                        "credential": credential,
                    }),
                )
                .await?;
        }

        // What the copy above loses: the credential's PRF secret.
        // `WebAuthn.getCredentials` exports the signing key but not the
        // hmac-secret, so the copied passkey signs fine and yields no
        // PRF outputs — and custody derives its keys from those, so a
        // login on the second device dies at "this platform cannot
        // unlock custody". A real synced passkey carries the secret
        // with it. Model that: evaluate the custody salts once on the
        // device that holds the secret, and graft the outputs into the
        // second device's assertions.
        let (key_output, kek_output) = custody_prf_outputs(first).await?;
        graft_prf_outputs(&second, &key_output, &kek_output).await?;
        Ok((second, authenticator))
    }

    /// The PRF outputs this driver's authenticator derives for the two
    /// custody salts — the values a platform keychain syncs with the
    /// passkey and CDP cannot export. One silent assertion; the page
    /// must be on the passkey's relying-party origin.
    async fn custody_prf_outputs(driver: &WebDriver) -> Result<(String, String)> {
        custody_prf_outputs_of(driver, None).await
    }

    /// [`custody_prf_outputs`] for one credential, by its base64 id as
    /// `WebAuthn.getCredentials` reports it, when the authenticator holds
    /// several.
    async fn custody_prf_outputs_of(
        driver: &WebDriver,
        credential: Option<&str>,
    ) -> Result<(String, String)> {
        let outcome = driver
            .execute_async(
                r#"
                const done = arguments[arguments.length - 1];
                const [keyContext, kekContext, credential] = [arguments[0], arguments[1], arguments[2]];
                const allowCredentials = credential ? [{
                    type: "public-key",
                    id: Uint8Array.from(atob(credential), letter => letter.charCodeAt(0)),
                }] : undefined;
                navigator.credentials.get({ publicKey: {
                    challenge: crypto.getRandomValues(new Uint8Array(32)),
                    allowCredentials,
                    userVerification: "required",
                    extensions: { prf: { eval: {
                        first: new TextEncoder().encode(keyContext),
                        second: new TextEncoder().encode(kekContext),
                    }}},
                }}).then(credential => {
                    const prf = (credential.getClientExtensionResults() || {}).prf;
                    if (!prf || !prf.results || !prf.results.first || !prf.results.second) {
                        return done({ error: "the source authenticator returned no PRF outputs" });
                    }
                    const b64 = buffer => btoa(String.fromCharCode(...new Uint8Array(buffer)));
                    done({ first: b64(prf.results.first), second: b64(prf.results.second) });
                }).catch(error => done({ error: String(error) }));
                "#,
                vec![
                    serde_json::json!(std::str::from_utf8(
                        tonk_identity::envelope::CUSTODY_KEY_CONTEXT
                    )?),
                    serde_json::json!(std::str::from_utf8(
                        tonk_identity::envelope::CUSTODY_KEK_CONTEXT
                    )?),
                    serde_json::json!(credential),
                ],
            )
            .await?;
        let outcome = outcome.json().clone();
        if let Some(error) = outcome.get("error").and_then(|error| error.as_str()) {
            return Err(anyhow!("could not read the custody PRF outputs: {error}"));
        }
        let field = |name: &str| -> Result<String> {
            outcome[name]
                .as_str()
                .map(str::to_owned)
                .with_context(|| format!("PRF read returned no {name} output"))
        };
        Ok((field("first")?, field("second")?))
    }

    /// Make every future document on `driver` answer custody assertions
    /// with `key_output`/`kek_output` (base64) as its PRF results.
    ///
    /// The assertion itself still runs against the local authenticator —
    /// the signature is real — only the extension outputs are replaced,
    /// which is the one thing the credential copy cannot carry.
    async fn graft_prf_outputs(
        driver: &WebDriver,
        key_output: &str,
        kek_output: &str,
    ) -> Result<()> {
        let script = format!(
            r#"
            (() => {{
                const outputs = {{ first: "{key_output}", second: "{kek_output}" }};
                const unb64 = text =>
                    Uint8Array.from(atob(text), letter => letter.charCodeAt(0)).buffer;
                const real = navigator.credentials.get.bind(navigator.credentials);
                navigator.credentials.get = async options => {{
                    const credential = await real(options);
                    const asked = options && options.publicKey
                        && options.publicKey.extensions && options.publicKey.extensions.prf;
                    if (asked) {{
                        const results = credential.getClientExtensionResults.bind(credential);
                        Object.defineProperty(credential, "getClientExtensionResults", {{
                            value: () => {{
                                const r = results();
                                r.prf = Object.assign({{}}, r.prf, {{ results: {{
                                    first: unb64(outputs.first),
                                    second: unb64(outputs.second),
                                }}}});
                                return r;
                            }},
                        }});
                    }}
                    return credential;
                }};
            }})();
            "#
        );
        let devtools = ChromeDevTools::new(driver.handle.clone());
        devtools
            .execute_cdp_with_params(
                "Page.addScriptToEvaluateOnNewDocument",
                serde_json::json!({ "source": script }),
            )
            .await?;
        Ok(())
    }

    async fn credential_count(driver: &WebDriver, authenticator_id: &str) -> Result<usize> {
        let devtools = ChromeDevTools::new(driver.handle.clone());
        let result = devtools
            .execute_cdp_with_params(
                "WebAuthn.getCredentials",
                serde_json::json!({ "authenticatorId": authenticator_id }),
            )
            .await?;
        result["credentials"]
            .as_array()
            .map(Vec::len)
            .ok_or_else(|| anyhow!("Chrome omitted the virtual authenticator credentials"))
    }

    async fn credential_ids(driver: &WebDriver, authenticator_id: &str) -> Result<Vec<String>> {
        let result = ChromeDevTools::new(driver.handle.clone())
            .execute_cdp_with_params(
                "WebAuthn.getCredentials",
                serde_json::json!({ "authenticatorId": authenticator_id }),
            )
            .await?;
        result["credentials"]
            .as_array()
            .map(|credentials| {
                credentials
                    .iter()
                    .filter_map(|credential| credential["credentialId"].as_str().map(str::to_owned))
                    .collect()
            })
            .ok_or_else(|| anyhow!("Chrome omitted the virtual authenticator credentials"))
    }

    async fn remove_credential(
        driver: &WebDriver,
        authenticator_id: &str,
        credential_id: &str,
    ) -> Result<()> {
        ChromeDevTools::new(driver.handle.clone())
            .execute_cdp_with_params(
                "WebAuthn.removeCredential",
                serde_json::json!({
                    "authenticatorId": authenticator_id,
                    "credentialId": credential_id,
                }),
            )
            .await?;
        Ok(())
    }

    /// Create an account and confirm its email, leaving it able to host
    /// spaces. Most callers want this.
    pub(crate) async fn sign_up(
        driver: &WebDriver,
        env: &TestEnvironment,
        email: &str,
    ) -> Result<()> {
        enroll_only(driver, env, email).await?;
        // The access service provisions nothing and serves nothing for a
        // customer that has not confirmed its email, so a signed-up
        // account cannot host a space until this happens.
        activate(driver, env, email).await?;
        Ok(())
    }

    /// Create an account and stop, leaving the customer `Registered`
    /// with its activation email unopened — the window in which the
    /// service refuses everything and the client queues it.
    pub(crate) async fn enroll_only(
        driver: &WebDriver,
        env: &TestEnvironment,
        email: &str,
    ) -> Result<()> {
        wait_for_service_worker(driver).await?;
        raise_cluster_from_hub(driver, env).await?;
        run_cluster_ceremony(driver, email).await?;
        // And that is where it stops. Creating an account leaves the
        // ceremony standing on "awaiting confirmation" — the emailed
        // link is the next step, and the cluster says so — so there is
        // no dashboard to land on yet. `activate` is what finishes it.
        Ok(())
    }

    /// Print the browser console (page and service worker alike) via
    /// chromedriver's classic log endpoint. Diagnostic only; requires
    /// the driver to have been created with TONK_E2E_CHROME_LOG set.
    async fn dump_browser_log(driver: &WebDriver, env: &TestEnvironment) {
        let path = format!("session/{}/se/log", driver.session_id());
        let Ok(url) = env.chromedriver.join(&path) else {
            return;
        };
        match reqwest::Client::new()
            .post(url)
            .json(&serde_json::json!({ "type": "browser" }))
            .send()
            .await
        {
            Ok(response) => eprintln!(
                "BROWSER LOG DUMP: {}",
                response.text().await.unwrap_or_default()
            ),
            Err(error) => eprintln!("BROWSER LOG DUMP failed: {error}"),
        }
    }

    /// Take the cluster down the way its own control does.
    async fn dismiss_register_dialog(driver: &WebDriver) -> Result<()> {
        driver.enter_default_frame().await?;
        driver
            .execute(
                r##"
                const back = document.querySelector("#tonk-register-dismiss");
                if (back) back.click();
                "##,
                Vec::new(),
            )
            .await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let gone = driver
                .execute(
                    r##"return !document.querySelector("#tonk-register");"##,
                    Vec::new(),
                )
                .await?;
            if gone.json().as_bool() == Some(true) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!("the cluster stayed up after dismiss"));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Run the account ceremony for `email` from the raised cluster.
    ///
    /// The panel that asked "create account or log in" before knowing
    /// the address is gone: one entry raises this, and the address
    /// lookup picks which ceremony runs. Every caller that used to click
    /// through those panels goes through here.
    pub(crate) async fn run_cluster_ceremony(driver: &WebDriver, email: &str) -> Result<()> {
        await_register_dialog(driver).await?;
        type_into_register_dialog(driver, email).await?;
        await_register_action(driver, "make account").await?;
        let before = driver
            .execute("return performance.timeOrigin", Vec::new())
            .await?
            .json()
            .clone();
        click_register_action(driver).await?;
        type_into_settled_row(driver, "display name", "Tab Owner").await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        loop {
            // Creating an account under an already-account-bound local
            // profile promotes a fresh profile. The worker replies only
            // after enrollment is durable, then the page reloads into it.
            if driver
                .execute("return performance.timeOrigin", Vec::new())
                .await
                .is_ok_and(|current| current.json() != &before)
            {
                wait_for_service_worker(driver).await?;
                return Ok(());
            }
            // One script, one read — see `run_cluster_login`: the row can
            // go with the dialog between a `find` and a `text`, and the
            // reads below must assert on the SAME text this poll saw.
            let passkey = driver
                .execute(
                    "const v = document.querySelector('#tonk-register-passkey-row .v');
                     return v ? v.textContent.trim() : '';",
                    Vec::new(),
                )
                .await
                .ok()
                .and_then(|value| value.json().as_str().map(str::to_owned))
                .unwrap_or_default();
            if !passkey.is_empty() {
                anyhow::ensure!(
                    passkey.contains(" on "),
                    "the passkey row names the device, got {passkey:?}",
                );
                // The ceremony hands enrollment off rather than awaiting a
                // receipt — it is a command now — so the row asking for the
                // emailed link is what says it landed. A caller that goes
                // straight to the inbox would otherwise read it before the
                // service had been asked to send anything.
                await_narrator_containing(driver, "confirmation link").await?;
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!(
                    "account creation neither settled nor reloaded after profile routing"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Sign in to an existing account for `email`, from an already raised
    /// cluster.
    ///
    /// The counterpart to [`run_cluster_ceremony`]: the address decides
    /// which of the two runs, so signing in is the same control and the
    /// same field, answered differently.
    pub(crate) async fn run_cluster_login(driver: &WebDriver, email: &str) -> Result<()> {
        await_register_dialog(driver).await?;
        type_into_register_dialog(driver, email).await?;
        await_register_action(driver, "sign in with passkey").await?;
        let before = driver
            .execute("return performance.timeOrigin", Vec::new())
            .await?
            .json()
            .clone();
        click_register_action(driver).await?;
        // Wait for the ceremony's own receipt before taking the cluster
        // down, the way signing up does. Dismissing on the click alone
        // races the assertion the platform is still holding, so a caller
        // that goes straight on to read the panel is reading it before
        // there is anything to read.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        loop {
            if driver
                .execute("return performance.timeOrigin", Vec::new())
                .await
                .is_ok_and(|current| current.json() != &before)
            {
                wait_for_service_worker(driver).await?;
                return Ok(());
            }
            // Read the row IN ONE SCRIPT rather than find-then-text.
            // The ceremony takes the dialog down as it finishes, so a
            // handle found on one poll could be gone before `text()`
            // reached it, and `?` on a stale handle failed the whole
            // test instead of simply polling again. Nothing here is
            // worth failing on: the row is either readable now or it is
            // not, and the deadline below is what gives up.
            let receipt = driver
                .execute(
                    "const dialog = document.querySelector('#tonk-register-dialog');
                     const v = document.querySelector('#tonk-register-passkey-row .v');
                     return { present: !!dialog, passkey: v ? v.textContent.trim() : '' };",
                    Vec::new(),
                )
                .await
                .ok()
                .map(|value| value.json().clone());
            let settled = receipt
                .as_ref()
                .and_then(|value| value["passkey"].as_str())
                .is_some_and(|text| !text.is_empty());
            if settled {
                dismiss_register_dialog(driver).await?;
                return Ok(());
            }
            // Profile routing can finish without rebuilding the top document:
            // in that case the ceremony removes its dialog and the account API
            // is the durable receipt. Do not accept disappearance alone — a
            // failed ceremony can also close — and only probe once it is gone.
            if receipt
                .as_ref()
                .is_some_and(|value| value["present"] == false)
                && let Ok(account) =
                    tokio::time::timeout(Duration::from_secs(2), get_json(driver, "/api/account"))
                        .await
                && let Ok(account) = account
                && account["status"] == 200
                && account["body"]["accountState"] == "ready"
            {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!(
                    "login neither settled nor reloaded after profile routing"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Confirm the emailed address from a SECOND TAB, leaving the
    /// tab that raised the ceremony exactly where it is.
    ///
    /// Which is what the emailed link does, and what the cluster
    /// requires: it is a DOM element with no persistence, so navigating
    /// the ceremony's own tab to the link and back destroys it, and the
    /// confirmation comes home to nothing. Activation reaches the
    /// waiting tab as a fact on profile main, which is why it can cross
    /// tabs at all.
    pub(crate) async fn activate_in_another_tab(
        driver: &WebDriver,
        env: &TestEnvironment,
        email: &str,
    ) -> Result<()> {
        let link = activation_link(env, email).await?;
        let ceremony = driver.window().await?;
        let confirm = driver.new_tab().await?;
        driver.switch_to_window(confirm).await?;
        goto(driver, &link).await?;
        element(driver, "#activate-accept").await?.click().await?;
        // Displayed, not merely present: the done panel is in the DOM
        // from page load, only hidden, so a presence wait returns while
        // the activation POST is still in flight — and closing the tab
        // then abandons the request and drops the flow's terminal
        // telemetry event. Visible means the response landed.
        wait_for_displayed(driver, "#activate-done").await?;
        driver.close_window().await?;
        driver.switch_to_window(ceremony).await?;
        Ok(())
    }

    async fn await_signup_hub(driver: &WebDriver) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            if driver.current_url().await?.path() == "/"
                && driver.find_all(By::Css("#tonk-register")).await?.is_empty()
            {
                return Ok(());
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "original tab did not finish signup"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// COLLAB-02: the actual emailed locator survives the passkey and activation
    /// ceremony, then joins through the same command as the native sender.
    #[dialog_common::test]
    async fn it_joins_an_emailed_space_after_creating_and_confirming_an_account(
        env: TestEnvironment,
    ) -> Result<()> {
        let sender = driver_with_prf(&env).await?;
        sign_up(&sender, &env, "email-sender@example.com").await?;
        let key = create_space_awaiting_remote(&sender, "Email invitation", true).await?;
        sender.enter_default_frame().await?;
        let pushed = post_json(
            &sender,
            &format!("/api/repository/{key}/branch/main/sync/push"),
            serde_json::json!({}),
        )
        .await?;
        successful_body("push invitation space", &pushed);
        let root = get_json(&sender, "/api/identity/root").await?;
        let root = successful_body("sending account", &root)["rootDid"].clone();
        let info = get_json(&sender, &format!("/api/repository/{key}")).await?;
        let subject = successful_body("shared space", &info)["subject"].clone();
        let branch = active_branch(&sender).await?;
        let id = "f2".repeat(32);
        let request = "request:browser-email-send";
        let field = |name: &str, kind: &str| serde_json::json!({"the":format!("xyz.tonk.send-email-invitation/{name}"),"as":kind,"cardinality":"one"});
        let dispatched = post_json(&sender, &format!("/api/repository/profile:tonk/branch/{branch}/transact"), serde_json::json!({"claims":[{"op":"assert","application":{
            "predicate":{"kind":"transient","concept":{"with":{
                "id":field("id","Text"),"email":field("email","Text"),"space":field("space","Entity"),"account":field("account","Entity")
            }}},"parameters":{"this":request,"id":id,"email":"email-recipient@example.com","space":subject,"account":root}
        }}]})).await?;
        successful_body("send email invitation", &dispatched);
        let rows = await_subscription(&sender, &format!("/api/repository/profile:tonk/branch/{branch}/query"), serde_json::json!({
            "predicate":{"with":{
                "state":{"the":"xyz.tonk.email-invitation-status/state","as":"Text","cardinality":"one"},
                "message":{"the":"xyz.tonk.email-invitation-status/message","as":"Text","cardinality":"one"}
            }},"terms":{"this":request,"state":{"?":{"name":"state"}},"message":{"?":{"name":"message"}}}
        }), "return (frame.conclusions || frame.asserted || []).some(row => row.fields?.state && row.fields.state !== 'pending');", 60000).await?;
        let outcomes = rows["conclusions"]
            .as_array()
            .or_else(|| rows["asserted"].as_array())
            .context("email outcome event has no rows")?;
        anyhow::ensure!(
            outcomes.iter().any(|row| row["fields"]["state"] == "sent"),
            "email send outcome: {rows}"
        );
        let inbox: Vec<(String, String)> = reqwest::get(env.access_service.join("_test/emails")?)
            .await?
            .json()
            .await?;
        let locator = inbox
            .iter()
            .find(|(to, link)| {
                to == "email-recipient@example.com" && link.contains("/email-invite#")
            })
            .context("invitation email missing")?
            .1
            .clone();
        sender.quit().await?;
        let recipient = driver_with_prf(&env).await?;
        goto(&recipient, &locator).await?;
        wait_for_displayed(&recipient, "#email-invite-account")
            .await?
            .click()
            .await?;
        run_cluster_ceremony(&recipient, "email-recipient@example.com").await?;
        activate_in_another_tab(&recipient, &env, "email-recipient@example.com").await?;
        wait_for_absent(&recipient, "#tonk-register").await?;
        assert_eq!(recipient.current_url().await?.path(), "/email-invite");
        assert_eq!(recipient.current_url().await?.fragment(), Some(id.as_str()));
        // A page reload after signup must retain the locator and find the account.
        recipient.refresh().await?;
        wait_for_displayed(&recipient, "#email-invite-join")
            .await?
            .click()
            .await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        while !recipient.current_url().await?.path().starts_with("/space/") {
            if tokio::time::Instant::now() >= deadline {
                let message = element(&recipient, "#email-invite-status")
                    .await?
                    .text()
                    .await?;
                return Err(anyhow!("email invitation did not join: {message}"));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let joined = get_json(&recipient, &format!("/api/repository/{key}")).await?;
        assert_eq!(
            successful_body("joined emailed space", &joined)["subject"],
            subject
        );
        recipient.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_finishes_signup_in_the_original_tab(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        let email = "activation-tab@example.com";
        wait_for_service_worker(&driver).await?;
        raise_cluster_from_hub(&driver, &env).await?;
        type_into_register_dialog(&driver, email).await?;
        await_register_action(&driver, "make account").await?;
        click_register_action(&driver).await?;
        element(&driver, "#tonk-register-name").await?;
        // An empty name cannot create the account or send its email.
        click_register_action(&driver).await?;
        await_narrator_containing(&driver, "Enter a display name").await?;
        let inbox: Vec<(String, String)> = reqwest::get(env.access_service.join("_test/emails")?)
            .await?
            .json()
            .await?;
        assert!(
            !inbox.iter().any(|(to, _)| to == email),
            "an empty name must not send verification email"
        );
        type_into_settled_row(&driver, "display name", "Tab Owner").await?;
        await_narrator_containing(&driver, "confirmation link").await?;
        let summary = account_summary(&driver).await?;
        assert_eq!(
            successful_body("pending account summary", &summary)["displayName"],
            "Tab Owner"
        );
        // Returning before verification must keep the ceremony waiting.
        driver
            .execute("window.dispatchEvent(new Event('focus'))", Vec::new())
            .await?;
        await_row_value(&driver, "email", "awaiting confirmation").await?;
        let original = driver.window().await?;
        let activation = driver.new_tab().await?;
        driver.switch_to_window(activation).await?;
        goto(&driver, &activation_link(&env, email).await?).await?;
        element(&driver, "#activate-accept").await?.click().await?;
        wait_for_displayed(&driver, "#activate-done").await?;
        assert!(driver.find_all(By::Css("#tonk-register")).await?.is_empty());
        assert_eq!(
            element(&driver, "#activate-done-title")
                .await?
                .text()
                .await?,
            "account activated"
        );
        assert!(
            element(&driver, "#activate-done")
                .await?
                .text()
                .await?
                .contains("Your spaces now open on your other devices. You can close this page.")
        );
        assert!(
            driver
                .find_all(By::Css(
                    "#activate-done a, #activate-done button, #activate-done input"
                ))
                .await?
                .is_empty()
        );
        driver.close_window().await?;
        driver.switch_to_window(original).await?;
        await_signup_hub(&driver).await?;
        let summary = account_summary(&driver).await?;
        assert_eq!(
            successful_body("account summary", &summary)["displayName"],
            "Tab Owner"
        );
        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_does_not_resume_signup_for_another_accounts_activation(
        env: TestEnvironment,
    ) -> Result<()> {
        let owner = driver_with_prf(&env).await?;
        enroll_only(&owner, &env, "link-owner@example.com").await?;
        let other = driver_with_prf(&env).await?;
        enroll_only(&other, &env, "other-account@example.com").await?;
        goto(
            &other,
            &activation_link(&env, "link-owner@example.com").await?,
        )
        .await?;
        element(&other, "#activate-accept").await?.click().await?;
        wait_for_displayed(&other, "#activate-done").await?;
        assert!(other.find_all(By::Css("#tonk-register")).await?.is_empty());
        let summary = account_summary(&other).await?;
        let summary = successful_body("other account summary", &summary);
        assert_eq!(summary["email"], "other-account@example.com");
        assert_eq!(summary["displayName"], "Tab Owner");
        owner.quit().await?;
        other.quit().await?;
        Ok(())
    }

    /// Present `email`'s activation invocation to the access service
    /// over plain HTTP — what another device's activation page does, as
    /// far as this browser can tell: nothing in it handles the link.
    async fn activate_over_http(env: &TestEnvironment, email: &str) -> Result<()> {
        use base64::Engine as _;
        let link = activation_link(env, email).await?;
        let encoded = link
            .split("ucan=")
            .nth(1)
            .ok_or_else(|| anyhow!("the activation link names no invocation"))?;
        let invocation = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded)?;
        let response = reqwest::Client::new()
            .post(env.access_service.join("ucan/")?)
            .header("content-type", "application/cbor")
            .body(invocation)
            .send()
            .await?;
        anyhow::ensure!(
            response.status().is_success(),
            "activation was refused: {}",
            response.status()
        );
        Ok(())
    }

    /// Copy every credential from one virtual authenticator to another:
    /// what a passkey manager's sync does, over CDP.
    async fn copy_credentials(
        from: &WebDriver,
        from_id: &str,
        to: &WebDriver,
        to_id: &str,
    ) -> Result<()> {
        let from_tools = ChromeDevTools::new(from.handle.clone());
        let to_tools = ChromeDevTools::new(to.handle.clone());
        let held = from_tools
            .execute_cdp_with_params(
                "WebAuthn.getCredentials",
                serde_json::json!({ "authenticatorId": from_id }),
            )
            .await?;
        let credentials = held["credentials"].as_array().cloned().unwrap_or_default();
        anyhow::ensure!(
            !credentials.is_empty(),
            "the first device holds a credential to copy"
        );
        for credential in credentials {
            to_tools
                .execute_cdp_with_params(
                    "WebAuthn.addCredential",
                    serde_json::json!({ "authenticatorId": to_id, "credential": credential }),
                )
                .await?;
        }
        Ok(())
    }

    /// Activation opened somewhere this browser cannot see still reaches
    /// the waiting ceremony, and QUICKLY: the gate stops refusing the
    /// account sweep, the sweep the ceremony itself is driving gets
    /// served, and THIS browser records the fact its subscription flips
    /// on. The cross-tab variant cannot pin this — an activating tab
    /// shares the worker and does the recording itself — and this exact
    /// seam is where the live flow broke: the reactor's cached branch
    /// session predated the upstream wiring, so every post-activation
    /// sweep failed `Branch main has no upstream`, forever.
    #[dialog_common::test]
    async fn it_notices_activation_performed_on_another_device(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        enroll_only(&driver, &env, "confirmed-elsewhere@example.com").await?;

        activate_over_http(&env, "confirmed-elsewhere@example.com").await?;

        // The waiting row resolves from the sweep alone — inside the
        // helper's one-minute patience, where the ceremony's own nudge
        // cadence is seconds.
        await_signup_hub(&driver).await?;
        driver.quit().await?;
        Ok(())
    }

    /// A stalled live subscription must not strand an already-verified signup.
    /// Verification happens elsewhere while the original tab stays visible,
    /// with no focus event or page reload to drive completion.
    #[dialog_common::test]
    async fn it_finishes_signup_when_activation_subscription_stalls(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        let email = "activation-stream-stalled@example.com";
        enroll_only(&driver, &env, email).await?;
        driver
            .execute(
                r#"const host = document.querySelector('#tonk-register');
               host.reset = host.update = () => {};"#,
                Vec::new(),
            )
            .await?;
        activate_over_http(&env, email).await?;
        let customer = get_json(&driver, "/api/customer").await?;
        assert_eq!(
            successful_body("verified customer", &customer)["status"],
            "Active"
        );
        await_signup_hub(&driver).await?;
        let summary = account_summary(&driver).await?;
        assert_eq!(
            successful_body("account summary", &summary)["displayName"],
            "Tab Owner"
        );
        driver.quit().await?;
        Ok(())
    }

    /// The whole three-device story. Device A starts registration and
    /// waits. Device B signs in with the same passkey while the email
    /// is unopened — parked on the same awaiting row, not an error.
    /// Device C (here: plain HTTP) opens the link. Both A and B then
    /// finish ON THEIR OWN: A's sweep is served and records the fact,
    /// and B's worker kept the assertion's derivation handles and
    /// completes the parked login — no second passkey tap.
    #[dialog_common::test]
    async fn it_finishes_both_waiting_devices_when_a_third_confirms(
        env: TestEnvironment,
    ) -> Result<()> {
        let email = "three-devices@example.com";
        let (device_a, authenticator_a) = driver_with_prf_authenticator(&env).await?;
        enroll_only(&device_a, &env, email).await?;

        // Device B: a separate browser holding the same passkey. The
        // credential copy carries the signing key but not the PRF
        // secret custody derives its keys from, so the second half of
        // what a platform keychain syncs is grafted alongside it — see
        // `second_device_with_same_passkey`.
        let (device_b, authenticator_b) = driver_with_prf_authenticator(&env).await?;
        copy_credentials(&device_a, &authenticator_a, &device_b, &authenticator_b).await?;
        let (key_output, kek_output) = custody_prf_outputs(&device_a).await?;
        graft_prf_outputs(&device_b, &key_output, &kek_output).await?;
        raise_cluster_from_hub(&device_b, &env).await?;
        type_into_register_dialog(&device_b, email).await?;
        await_register_action(&device_b, "sign in with passkey").await?;
        click_register_action(&device_b).await?;
        // Refused by the gate, and parked rather than failed.
        await_row_value(&device_b, "email", "awaiting confirmation").await?;

        // Device C.
        activate_over_http(&env, email).await?;

        // Device A's ceremony resolves from its own sweep.
        await_signup_hub(&device_a).await?;
        // Device B's parked login finishes silently: verified, with the
        // passkey row the completed sign-in shows — and nothing asked
        // for a second assertion.
        await_signup_hub(&device_b).await?;

        device_a.quit().await?;
        device_b.quit().await?;
        Ok(())
    }

    /// Follow the emailed activation link and accept, leaving the
    /// customer `Active` and its queued work drained.
    pub(crate) async fn activate(
        driver: &WebDriver,
        env: &TestEnvironment,
        email: &str,
    ) -> Result<()> {
        let link = activation_link(env, email).await?;
        let account = driver.current_url().await?;
        goto(driver, &link).await?;
        element(driver, "#activate-accept").await?.click().await?;
        // Displayed, not merely present: the done panel is in the DOM
        // from page load, only hidden, so a presence wait returns while
        // the activation POST is still in flight — and navigating away
        // then abandons the request and drops the flow's terminal
        // telemetry event. Visible means the response landed.
        wait_for_displayed(driver, "#activate-done").await?;
        // Activation is what unblocks the deferred account work, and the
        // custody-cell publish in that queue is what every later ceremony
        // (unlock, CLI approval, legacy link) resolves. The dashboard
        // publishes it in the background of its load, so returning as
        // soon as the page renders hands a race to whatever the caller
        // does next: navigating away kills the in-flight publish, and a
        // profile rotation orphans it — both of which surfaced in CI as
        // "no account custody is published for this passkey". Stay on
        // the Hub until the queue says the backup settled.
        goto(driver, env.tonk_web.as_str()).await?;
        wait_for_backup_done(driver).await?;
        // Back to where the caller was: activation is a detour, not a
        // navigation the caller asked for.
        goto(driver, account.as_str()).await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_captures_the_ordered_signup_account_journey(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        install_account_capture_fixture(&driver).await?;
        sign_up(&driver, &env, "observability-signup@example.com").await?;

        let events = captured_account_events(&driver).await?;
        let wire = serde_json::to_string(&events)?;
        for sentinel in [
            "observability-signup@example.com",
            "did:key:",
            "credentialId",
            "activation?ucan=",
            "/api/account",
            "127.0.0.1",
        ] {
            anyhow::ensure!(
                !wire.contains(sentinel),
                "captured account payload exposed privacy sentinel {sentinel:?}: {wire}"
            );
        }

        let expected = [
            (
                "open_registration",
                "finished",
                "input",
                Some("success"),
                None,
            ),
            ("create_account", "started", "input", None, None),
            ("create_account", "checkpoint", "email_lookup", None, None),
            ("create_account", "checkpoint", "passkey_create", None, None),
            (
                "create_account",
                "finished",
                "activation_wait",
                Some("blocked"),
                Some("awaiting_activation"),
            ),
            ("activate_account", "started", "input", None, None),
            (
                "activate_account",
                "finished",
                "complete",
                Some("success"),
                None,
            ),
        ];
        let mut cursor = 0;
        for (action, phase, stage, result, failure) in expected {
            let Some(offset) = events[cursor..].iter().position(|event| {
                let properties = &event["properties"];
                properties["action"] == action
                    && properties["phase"] == phase
                    && properties["stage"] == stage
                    && result.is_none_or(|value| properties["result"] == value)
                    && failure.is_none_or(|value| properties["failure_kind"] == value)
            }) else {
                anyhow::bail!(
                    "signup account_event sequence missed {action}/{phase}/{stage}: {events:?}"
                );
            };
            cursor += offset + 1;
        }

        let mut terminals = std::collections::HashMap::<String, usize>::new();
        for event in &events {
            if event["properties"]["phase"] == "finished"
                && let Some(attempt_id) = event["properties"]["attempt_id"].as_str()
            {
                *terminals.entry(attempt_id.to_owned()).or_default() += 1;
            }
        }
        anyhow::ensure!(
            terminals.values().all(|count| *count == 1),
            "an account attempt emitted more than one terminal event: {events:?}"
        );

        driver.quit().await?;
        Ok(())
    }

    /// Signing in on a second device before the emailed link is opened
    /// waits, rather than failing.
    ///
    /// The regression this pins: `existing` meant "an account exists for
    /// this address", and the ceremony read it as "the account is
    /// activated" — so a second device closed the ceremony, could not
    /// hydrate the account branch, and showed "We couldn't finish logging
    /// you in" with nothing to act on. What it is actually waiting for is
    /// an email someone has not opened yet, on a device that may not be
    /// this one.
    ///
    /// Two things had to be true for the wait to work at all, and both are
    /// exercised here:
    ///
    /// - the passkey's custody space must be PROVISIONED even though the
    ///   customer is unconfirmed, or the gate refuses with "not
    ///   provisioned" and `Recourse::None` — a dead end
    /// - the gate's refusal must be readable as "waiting on the email",
    ///   which is what turns it into a row instead of an error
    #[cfg(feature = "integration-tests")]
    #[dialog_common::test]
    async fn it_waits_for_the_email_when_a_second_device_signs_in(
        env: TestEnvironment,
    ) -> Result<()> {
        const EMAIL: &str = "second-device@example.com";

        // First device: enrol, and stop. The link is never opened, so the
        // customer stays unconfirmed for the whole test.
        let (first, authenticator) = driver_with_prf_authenticator(&env).await?;
        enroll_only(&first, &env, EMAIL).await?;

        // A second device holding the same passkey. A fresh profile is
        // what makes it a different device; the shared virtual
        // authenticator is what makes it the same person.
        let (second, _second_authenticator) =
            second_device_with_same_passkey(&env, &first, &authenticator).await?;
        wait_for_service_worker(&second).await?;
        raise_cluster_from_hub(&second, &env).await?;
        type_into_register_dialog(&second, EMAIL).await?;
        // The address is taken, so the offer is to sign in rather than
        // create — that much already worked.
        await_register_action(&second, "sign in with passkey").await?;
        click_register_action(&second).await?;

        // What this test exists for: a row naming the outstanding step,
        // not a failure. The ceremony stays up, because the thing it
        // waits on has not happened yet.
        let row = match element(&second, "#tonk-register-confirm-row").await {
            Ok(row) => row,
            Err(error) => {
                if let Ok(status) = second.find(By::Css("#tonk-register-status")).await {
                    let text = status.text().await.unwrap_or_default();
                    eprintln!("PROBE register status: {text:?}");
                }
                dump_browser_log(&second, &env).await;
                return Err(error);
            }
        };
        let text = row.text().await?;
        assert!(
            text.contains("awaiting confirmation"),
            "a second device should wait on the email, got {text:?}"
        );

        let status = element(&second, "#tonk-register-status")
            .await?
            .text()
            .await?;
        assert!(
            !status.contains("couldn't finish"),
            "and must not report a failure for a wait: {status:?}"
        );
        assert!(
            status.contains("confirmation link"),
            "it should name the step that finishes this: {status:?}"
        );

        first.quit().await?;
        second.quit().await?;
        Ok(())
    }

    /// The whole recovery-phrase journey a directory reviewer depends on
    /// (BUG-343, BUG-344): set up a phrase from settings on one browser,
    /// then sign in with nothing but the twelve words on a fresh browser
    /// that has no passkey at all, and land in the same account.
    ///
    /// The words are read off the top document's card, where they are
    /// shown, and three of them are asked back before the passkey is.
    #[dialog_common::test]
    async fn it_sets_up_a_recovery_phrase_and_signs_in_with_it_in_a_fresh_browser(
        env: TestEnvironment,
    ) -> Result<()> {
        const EMAIL: &str = "recovery-phrase@example.com";

        let first = driver_with_prf(&env).await?;
        sign_up(&first, &env, EMAIL).await?;
        first.enter_default_frame().await?;
        let root = get_json(&first, "/api/identity/root").await?;
        let root = successful_body("root after sign-up", &root)["rootDid"]
            .as_str()
            .context("root status omitted rootDid")?
            .to_string();

        // Setup: acknowledge that it cannot be revoked, then ask for it.
        open_hub_settings(&first, &env).await?;
        let ack = wait_for_displayed(&first, "[data-recovery-ack]").await?;
        let rect = ack.rect().await?;
        assert_eq!(rect.width, rect.height, "expected a square checkbox");
        assert!((16.0..=24.0).contains(&rect.width));
        let setup = wait_for_displayed(&first, "[data-add-recovery-phrase]").await?;
        assert!(!setup.is_enabled().await?);
        click(&first, ".recovery-ack span").await?;
        assert!(ack.is_selected().await?);
        assert!(setup.is_enabled().await?);
        click(&first, "[data-add-recovery-phrase]").await?;

        // The words show in the top document, never in the guest.
        first.enter_default_frame().await?;
        wait_for_displayed(&first, "#tonk-phrase-words").await?;
        let words: Vec<String> = first
            .execute(
                "return [...document.querySelectorAll('#tonk-phrase-words li')]
                   .map((li) => li.textContent.replace(/^\\s*\\d+\\.\\s*/, '').trim());",
                Vec::new(),
            )
            .await?
            .convert()?;
        assert_eq!(
            words.len(),
            12,
            "a recovery phrase is twelve words: {words:?}"
        );

        // The card is the same task sheet as every other dialog: a modal
        // page with the sheet centred on it, not a corner card.
        let geometry = first
            .execute(
                "const dialog = document.querySelector('dialog[data-phrase-dialog] .tc-card.fabb-task');
                 if (!dialog) return null;
                 const rect = dialog.getBoundingClientRect();
                 const frame = document.querySelector('[data-phrase-dialog]');
                 return { centre: rect.left + rect.width / 2,
                          viewport: frame.getBoundingClientRect().left + frame.clientWidth / 2,
                          width: rect.width };",
                Vec::new(),
            )
            .await?;
        let geometry = geometry.json();
        let off_centre = (geometry["centre"].as_f64().unwrap_or(0.0)
            - geometry["viewport"].as_f64().unwrap_or(f64::MAX))
        .abs();
        assert!(
            off_centre < 2.0 && geometry["width"].as_f64().unwrap_or(0.0) > 432.0,
            "the recovery phrase dialog is centred and wider than the corner card: {geometry}"
        );

        // Copy puts the twelve words, in order, on the clipboard.
        ChromeDevTools::new(first.handle.clone())
            .execute_cdp_with_params(
                "Browser.grantPermissions",
                serde_json::json!({
                    "permissions": ["clipboardReadWrite", "clipboardSanitizedWrite"],
                }),
            )
            .await?;
        click(&first, "#tonk-phrase-copy").await?;
        wait_for_text_containing(&first, "#tonk-phrase-copy", "copied").await?;
        let copied = first
            .execute_async(
                "const done = arguments[arguments.length - 1];
                 navigator.clipboard.readText().then(done, error => done('ERROR ' + error));",
                Vec::new(),
            )
            .await?;
        let copied = copied.json().as_str().context("clipboard omitted text")?;
        let expected: Vec<_> = words
            .iter()
            .enumerate()
            .map(|(index, word)| format!("{}. {word}", index + 1))
            .collect();
        assert!(
            copied.lines().eq(expected.iter().map(String::as_str)),
            "clipboard should contain twelve numbered words in display order"
        );
        click(&first, "#tonk-phrase-written").await?;
        wait_for_displayed(&first, "#tonk-phrase-check-0").await?;
        // Enter back the three words the card asks for, by position.
        first
            .execute(
                "const words = arguments[0];
                 for (const label of document.querySelectorAll('#tonk-phrase-checks label')) {
                   const position = Number(label.textContent.match(/word (\\d+)/)[1]);
                   const input = label.querySelector('input');
                   input.value = words[position - 1];
                   input.dispatchEvent(new Event('input', { bubbles: true }));
                 }",
                vec![serde_json::json!(words)],
            )
            .await?;
        click(&first, "#tonk-custody-continue").await?;
        wait_for_text_containing(&first, "#tonk-custody-text", "recovery phrase is saved").await?;

        // Settings now shows it, and offers no second one.
        open_hub_settings(&first, &env).await?;
        wait_for_displayed(&first, "[data-recovery-phrase-row]").await?;
        let offered = first
            .execute(
                "const setup = document.querySelector('[data-recovery-setup]');
                 return !!setup && setup.checkVisibility();",
                Vec::new(),
            )
            .await?;
        assert_eq!(
            offered.json().as_bool(),
            Some(false),
            "setup is offered only once"
        );

        // A fresh browser with no authenticator: only the words.
        let second = env.driver().await?;
        wait_for_service_worker(&second).await?;
        raise_cluster_from_hub(&second, &env).await?;
        click(&second, "#tonk-register-phrase-switch").await?;
        let field = wait_for_displayed(&second, "#tonk-register-phrase").await?;
        let size = second
            .execute(
                "const field = document.querySelector('#tonk-register-phrase');
                 const rect = field.getBoundingClientRect();
                 const style = getComputedStyle(field);
                 const content = field.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom);
                 return { width: rect.width, lines: content / parseFloat(style.lineHeight) };",
                Vec::new(),
            )
            .await?;
        let size = size.json();
        assert!(
            size["lines"].as_f64().unwrap_or(0.0) >= 4.0
                && size["width"].as_f64().unwrap_or(0.0) >= 300.0,
            "the phrase field has room for twelve words: {size}"
        );
        wait_for_text_containing(&second, "#tonk-register-word-count", "0 of 12").await?;
        field.send_keys(copied).await?;
        wait_for_text_containing(&second, "#tonk-register-word-count", "12 of 12").await?;
        click(&second, "#tonk-register-phrase-login").await?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            second.enter_default_frame().await?;
            if let Ok(status) = get_json(&second, "/api/identity/root").await
                && status["body"]["rootDid"].as_str() == Some(root.as_str())
            {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                if let Ok(status) = second.find(By::Css("#tonk-register-status")).await {
                    eprintln!(
                        "PROBE register status: {:?}",
                        status.text().await.unwrap_or_default()
                    );
                }
                dump_browser_log(&second, &env).await;
                anyhow::bail!("the fresh browser never signed in to {root} with the phrase");
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        first.quit().await?;
        second.quit().await?;
        Ok(())
    }

    /// Signing in on a browser that has never seen the account, the
    /// spaces take as long as the account's sync to arrive, and the Hub
    /// says they are on their way (BUG-351). A person who clicks back to
    /// their spaces meanwhile sees that notice, never "No spaces yet",
    /// and never the page's default view: that click used to land the
    /// tab on a notation dump of its site, because the browser had
    /// withdrawn its own library ahead of the account's and drew the
    /// half-made branch. Once the spaces arrive, the notice goes.
    ///
    /// The second browser's service worker is throttled to a slow 3G
    /// link, so the sync takes long enough to click during it, as it does
    /// for an account with real content.
    /// In a dark scheme the sign-in page wears the hub's and settings'
    /// dark paper and ink, not the light task page gooey keeps (a light
    /// page between a dark hub and dark settings), and its inline link
    /// reads as ink rather than the light fallback, dark plum on the dark
    /// sheet.
    // Storybook LIFE-32: account dialogs wear settings' palette in both schemes.
    #[dialog_common::test]
    async fn it_draws_the_sign_in_page_in_the_schemes_the_hub_does(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = env.driver().await?;
        for dark in [true, false] {
            ChromeDevTools::new(driver.handle.clone())
                .execute_cdp_with_params(
                    "Emulation.setEmulatedMedia",
                    serde_json::json!({ "features": [
                        { "name": "prefers-color-scheme", "value": if dark { "dark" } else { "light" } },
                    ] }),
                )
                .await?;
            wait_for_service_worker(&driver).await?;
            raise_cluster_from_hub(&driver, &env).await?;
            wait_for_displayed(&driver, "#tonk-register .fabb-page").await?;
            let page = driver
                .execute(
                    r#"const style = (el) => el && getComputedStyle(el);
                       const page = style(document.querySelector('#tonk-register .fabb-page'));
                       const link = style(document.querySelector('#tonk-register .fabb-inline-action'));
                       return { background: page.backgroundColor, color: page.color, link: link?.color };"#,
                    Vec::new(),
                )
                .await?
                .json()
                .clone();
            // tonk-look.css's ground and ink, which the hub wears too.
            let (ground, ink) = if dark {
                ("rgb(24, 13, 18)", "rgb(247, 246, 245)")
            } else {
                ("rgb(232, 230, 228)", "rgb(56, 24, 42)")
            };
            anyhow::ensure!(
                page["background"] == ground && page["color"] == ink,
                "the sign-in page in the {} scheme must wear the hub's ground and ink: {page}",
                if dark { "dark" } else { "light" }
            );
            anyhow::ensure!(
                page["link"] == ink,
                "its inline link must be ink, not a fallback from the other scheme: {page}"
            );
        }
        driver.quit().await?;
        Ok(())
    }

    // Storybook LIFE-31: a first sign-in says the spaces are arriving and never draws a half-synced page.
    #[dialog_common::test]
    async fn it_shows_the_account_arriving_after_a_first_sign_in(
        env: TestEnvironment,
    ) -> Result<()> {
        const EMAIL: &str = "account-arriving@example.com";
        const SPACES: usize = 3;

        let first = driver_with_prf(&env).await?;
        sign_up(&first, &env, EMAIL).await?;
        for index in 0..SPACES {
            create_space_awaiting_remote(&first, &format!("Arriving {index}"), true).await?;
        }
        let words = set_up_recovery_phrase(&first, &env).await?;

        let second = env.driver().await?;
        wait_for_service_worker(&second).await?;
        raise_cluster_from_hub(&second, &env).await?;
        click(&second, "#tonk-register-phrase-switch").await?;
        wait_for_displayed(&second, "#tonk-register-phrase")
            .await?
            .send_keys(words.join(" "))
            .await?;
        throttle_service_workers(&second).await?;
        click(&second, "#tonk-register-phrase-login").await?;

        // What the Hub shows, read afresh on every look: the guest is
        // re-entered each time, as a navigation may replace it. A look
        // that cannot read the guest (mid-navigation) reads as
        // `unreadable` and is waited through; the default view drawn is
        // the one failure.
        let look = async |driver: &WebDriver| -> Result<serde_json::Value> {
            let read = async {
                // The guest renders at an opaque origin, so where the tab
                // is comes from the top document.
                driver.enter_default_frame().await?;
                let path = driver.current_url().await?.path().to_owned();
                enter_guest(driver).await?;
                let mut seen = driver
                        .execute(
                            r#"const shown = (el) => !!el && el.checkVisibility();
                               const dumps = [...document.querySelectorAll('[data-tonk-display-default-notice], tonk-notation')]
                                 .map((el) => {
                                   const host = el.closest('tonk-display');
                                   return `${el.localName} model=${host?.getAttribute('model')} entity=${host?.getAttribute('entity')}: ${el.textContent.trim().slice(0, 160)}`;
                                 });
                               return {
                                 dump: dumps.length > 0,
                                 dumps,
                                 notice: shown(document.querySelector('[data-account-linking]')),
                                 empty: [...document.querySelectorAll('[data-spaces-sheet] .hub-empty:not(.hub-failed)')].some(shown),
                                 spaces: document.querySelectorAll('[data-spaces-sheet] [data-id]').length,
                                 home: [...document.querySelectorAll('a[href="/"]')].some(shown),
                               };"#,
                            Vec::new(),
                        )
                        .await?
                        .json()
                        .clone();
                seen["path"] = serde_json::Value::String(path);
                anyhow::Ok(seen)
            };
            let seen = match read.await {
                Ok(seen) => seen,
                Err(error) => return Ok(serde_json::json!({ "unreadable": error.to_string() })),
            };
            anyhow::ensure!(
                seen["dump"] == false,
                "the page drew its default view while the account arrived: {seen}"
            );
            Ok(seen)
        };
        let until = |seconds| tokio::time::Instant::now() + Duration::from_secs(seconds);

        // Signed in, the account is on its way: the notice says so.
        let deadline = until(60);
        loop {
            let seen = look(&second).await?;
            if seen["notice"] == true && seen["home"] == true {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the Hub never said the account was arriving: {seen}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // Back and forth between the spaces and settings while they are
        // still on their way: the clicks the bug report made, through the
        // whole sync rather than at one moment in it, since the window in
        // which the page used to break opens a little after sign-in and
        // lasts until the account's library lands. Whichever link the page
        // shows at this size is clicked (`close` or the spaces tab back,
        // the account menu's settings link out).
        let navigate = async |driver: &WebDriver, selector: &str| -> Result<bool> {
            enter_guest(driver).await?;
            Ok(driver
                .execute(
                    r#"const link = [...document.querySelectorAll(arguments[0])].find((el) => el.checkVisibility());
                       link?.click();
                       return !!link;"#,
                    vec![serde_json::json!(selector)],
                )
                .await?
                .json()
                == &serde_json::Value::Bool(true))
        };
        let mut waited = false;
        let mut last_click = tokio::time::Instant::now() - Duration::from_secs(10);
        let deadline = until(120);
        loop {
            let seen = look(&second).await?;
            if seen["spaces"].as_u64() == Some(SPACES as u64) {
                break;
            }
            if seen["path"] == "/" && seen["notice"] == true {
                anyhow::ensure!(
                    seen["empty"] == false,
                    "with the spaces on their way the Hub says so, and not that there are none: {seen}"
                );
                waited = true;
            }
            if last_click.elapsed() >= Duration::from_millis(1500) {
                let to = if seen["path"] == "/" {
                    r#"a[href="/settings"]"#
                } else {
                    r#"a[href="/"]"#
                };
                if navigate(&second, to).await.unwrap_or(false) {
                    last_click = tokio::time::Instant::now();
                }
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the account's spaces never arrived: {seen}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        anyhow::ensure!(
            waited,
            "the sync ended before the click landed, so the waiting Hub was never seen"
        );

        // They are here: the notice goes.
        let deadline = until(30);
        loop {
            let seen = look(&second).await?;
            if seen["notice"] == false {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the arriving notice stayed after the spaces arrived: {seen}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        first.quit().await?;
        second.quit().await?;
        Ok(())
    }

    /// Set up a recovery phrase from settings and return its twelve words,
    /// the way `it_sets_up_a_recovery_phrase_and_signs_in_with_it_in_a_fresh_browser`
    /// does without its checks on the dialog itself.
    async fn set_up_recovery_phrase(
        driver: &WebDriver,
        env: &TestEnvironment,
    ) -> Result<Vec<String>> {
        open_hub_settings(driver, env).await?;
        click(driver, ".recovery-ack span").await?;
        click(driver, "[data-add-recovery-phrase]").await?;
        driver.enter_default_frame().await?;
        wait_for_displayed(driver, "#tonk-phrase-words").await?;
        let words: Vec<String> = driver
            .execute(
                "return [...document.querySelectorAll('#tonk-phrase-words li')]
                   .map((li) => li.textContent.replace(/^\\s*\\d+\\.\\s*/, '').trim());",
                Vec::new(),
            )
            .await?
            .convert()?;
        anyhow::ensure!(
            words.len() == 12,
            "a recovery phrase is twelve words: {words:?}"
        );
        click(driver, "#tonk-phrase-written").await?;
        wait_for_displayed(driver, "#tonk-phrase-check-0").await?;
        driver
            .execute(
                "const words = arguments[0];
                 for (const label of document.querySelectorAll('#tonk-phrase-checks label')) {
                   const position = Number(label.textContent.match(/word (\\d+)/)[1]);
                   const input = label.querySelector('input');
                   input.value = words[position - 1];
                   input.dispatchEvent(new Event('input', { bubbles: true }));
                 }",
                vec![serde_json::json!(words)],
            )
            .await?;
        click(driver, "#tonk-custody-continue").await?;
        wait_for_text_containing(driver, "#tonk-custody-text", "recovery phrase is saved").await?;
        Ok(words)
    }

    /// Throttle every service worker the browser runs to a slow 3G link.
    ///
    /// Throttling the page does not reach its service worker, which is
    /// what syncs the account, so each worker target is attached from the
    /// page's DevTools session and throttled through it.
    async fn throttle_service_workers(driver: &WebDriver) -> Result<()> {
        let devtools = ChromeDevTools::new(driver.handle.clone());
        let targets = devtools.execute_cdp("Target.getTargets").await?;
        let workers: Vec<String> = targets["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|target| target["type"] == "service_worker")
            .filter_map(|target| target["targetId"].as_str().map(str::to_owned))
            .collect();
        anyhow::ensure!(
            !workers.is_empty(),
            "no service worker to throttle: {targets}"
        );
        for target in workers {
            let attached = devtools
                .execute_cdp_with_params(
                    "Target.attachToTarget",
                    serde_json::json!({ "targetId": target, "flatten": false }),
                )
                .await?;
            let session = attached["sessionId"]
                .as_str()
                .context("attaching a service worker named no session")?
                .to_owned();
            let commands = [
                serde_json::json!({ "id": 1, "method": "Network.enable", "params": {} }),
                serde_json::json!({
                    "id": 2,
                    "method": "Network.emulateNetworkConditions",
                    "params": {
                        "offline": false,
                        "latency": 563,
                        "downloadThroughput": 180 * 1024,
                        "uploadThroughput": 84 * 1024,
                    },
                }),
            ];
            for command in commands {
                devtools
                    .execute_cdp_with_params(
                        "Target.sendMessageToTarget",
                        serde_json::json!({ "sessionId": session, "message": command.to_string() }),
                    )
                    .await?;
            }
        }
        Ok(())
    }

    /// A passkey added from settings opens the account on its own
    /// (BUG-346): the worker adds it with one `/custody/add`, which
    /// writes its custody cell and provisions its custody space, so a
    /// fresh browser holding only that passkey signs in to the same
    /// account. Before, the added passkey was only recorded locally and a
    /// new device could not open the account with it.
    #[cfg(feature = "integration-tests")]
    #[dialog_common::test]
    async fn it_signs_in_on_a_fresh_browser_with_only_an_added_passkey(
        env: TestEnvironment,
    ) -> Result<()> {
        const EMAIL: &str = "added-passkey@example.com";

        let (first, authenticator) = driver_with_prf_authenticator(&env).await?;
        sign_up(&first, &env, EMAIL).await?;
        first.enter_default_frame().await?;
        let root = get_json(&first, "/api/identity/root").await?;
        let root = successful_body("root after sign-up", &root)["rootDid"]
            .as_str()
            .context("root status omitted rootDid")?
            .to_string();

        let held = || async {
            let held = ChromeDevTools::new(first.handle.clone())
                .execute_cdp_with_params(
                    "WebAuthn.getCredentials",
                    serde_json::json!({ "authenticatorId": authenticator }),
                )
                .await?;
            anyhow::Ok(held["credentials"].as_array().cloned().unwrap_or_default())
        };
        let before = held().await?;
        assert_eq!(before.len(), 1, "sign-up registers one passkey");

        open_hub_settings(&first, &env).await?;
        click(&first, "[data-add-passkey]").await?;

        // The new credential, and the card's confirmation if the guest's
        // click did not carry the ceremony on its own.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let added = loop {
            let now = held().await?;
            if now.len() == 2 {
                break now
                    .into_iter()
                    .find(|credential| !before.contains(credential))
                    .context("the added credential is the one sign-up did not make")?;
            }
            first.enter_default_frame().await?;
            if let Ok(button) = first.find(By::Css("#tonk-custody-continue")).await
                && button.is_displayed().await.unwrap_or(false)
            {
                let _ = button.click().await;
            }
            if tokio::time::Instant::now() >= deadline {
                dump_browser_log(&first, &env).await;
                anyhow::bail!("adding a passkey never registered a second credential");
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        let added_id = added["credentialId"]
            .as_str()
            .context("Chrome omitted the added credential's id")?
            .to_string();

        // Settings lists both passkeys once the addition is recorded.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            open_hub_settings(&first, &env).await?;
            let listed = first
                .execute(
                    "return document.querySelectorAll('[data-settings-passkey-device]').length;",
                    Vec::new(),
                )
                .await?;
            if listed.json().as_u64() == Some(2) {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                dump_browser_log(&first, &env).await;
                anyhow::bail!("settings never listed the added passkey");
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        // A fresh browser holding only the added passkey, with the PRF
        // outputs that credential derives (the one thing CDP cannot copy).
        first.enter_default_frame().await?;
        let (key_output, kek_output) = custody_prf_outputs_of(&first, Some(&added_id)).await?;
        let (second, second_authenticator) = driver_with_prf_authenticator(&env).await?;
        ChromeDevTools::new(second.handle.clone())
            .execute_cdp_with_params(
                "WebAuthn.addCredential",
                serde_json::json!({ "authenticatorId": second_authenticator, "credential": added }),
            )
            .await?;
        graft_prf_outputs(&second, &key_output, &kek_output).await?;
        wait_for_service_worker(&second).await?;
        raise_cluster_from_hub(&second, &env).await?;
        type_into_register_dialog(&second, EMAIL).await?;
        await_register_action(&second, "sign in with passkey").await?;
        click_register_action(&second).await?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            second.enter_default_frame().await?;
            if let Ok(status) = get_json(&second, "/api/identity/root").await
                && status["body"]["rootDid"].as_str() == Some(root.as_str())
            {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                if let Ok(status) = second.find(By::Css("#tonk-register-status")).await {
                    eprintln!(
                        "PROBE register status: {:?}",
                        status.text().await.unwrap_or_default()
                    );
                }
                dump_browser_log(&second, &env).await;
                anyhow::bail!("the fresh browser never signed in to {root} with the added passkey");
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        first.quit().await?;
        second.quit().await?;
        Ok(())
    }

    /// An account that has not opened its activation link is offered no
    /// recovery phrase: settings says to activate first, and there is no
    /// setup to start.
    #[dialog_common::test]
    async fn it_offers_no_recovery_phrase_before_activation(env: TestEnvironment) -> Result<()> {
        const EMAIL: &str = "recovery-phrase-inactive@example.com";

        let driver = driver_with_prf(&env).await?;
        enroll_only(&driver, &env, EMAIL).await?;
        dismiss_register_dialog(&driver).await?;
        goto(&driver, env.tonk_web.join("settings")?.as_str()).await?;
        enter_hub(&driver).await?;
        wait_for_displayed(&driver, "[data-recovery-panel] .recovery-inactive").await?;
        let setup = driver
            .execute(
                "const button = document.querySelector('[data-add-recovery-phrase]');
                 return !!button && button.checkVisibility();",
                Vec::new(),
            )
            .await?;
        assert_eq!(
            setup.json().as_bool(),
            Some(false),
            "no setup before activation"
        );
        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_explains_email_verification_before_account_sync(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        enroll_only(&driver, &env, "verify-first@example.com").await?;

        // The ceremony is still standing, and it is what the person is
        // looking at — so it is where the next step has to be named. The
        // panel behind it used to carry this notice, back when creation
        // happened in the panel itself.
        let notice = element(&driver, "#tonk-register-status")
            .await?
            .text()
            .await?;
        assert!(
            notice.contains("confirmation link"),
            "pending setup should direct the person to the emailed link: {notice:?}"
        );
        assert!(
            !notice.contains("hydration") && !notice.contains("could not be synchronized"),
            "pending setup should not expose account-state implementation terms: {notice:?}"
        );
        assert!(
            !notice.contains("reload /settings"),
            "opening the emailed link should be the only requested next step: {notice:?}"
        );

        // Behind the cluster the account is registered and nothing more:
        // the worker says so, and the emailed link is what changes it.
        let customer = get_json(&driver, "/api/customer").await?;
        assert_eq!(
            successful_body("read the customer state", &customer)["status"],
            "Registered",
            "an unconfirmed account is registered, not active"
        );

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_restores_registration_focus_to_the_guest_opener(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        wait_for_service_worker(&driver).await?;
        goto(&driver, env.tonk_web.as_str()).await?;

        enter_hub(&driver).await?;
        let opener = wait_for_displayed(&driver, "[data-account-trigger]").await?;
        opener.click().await?;
        await_register_dialog(&driver).await?;

        driver.enter_default_frame().await?;
        // Send the dismissal to the visible ceremony. A global action can
        // still target the sealed guest while the non-modal dialog opens.
        wait_for_displayed(&driver, "#tonk-register-email")
            .await?
            .send_keys(Key::Escape)
            .await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if driver.find(By::Css("#tonk-register")).await.is_err() {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "registration remained after Escape"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let focus_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let outer = driver
                .execute(
                    r#"return document.activeElement?.matches('tonk-site > iframe') || false;"#,
                    Vec::new(),
                )
                .await?;
            if outer.json() == true {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < focus_deadline,
                "focus did not return through the sealed Hub frame"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        enter_hub(&driver).await?;
        loop {
            let guest = driver
                .execute(
                    r#"return document.activeElement?.matches('[data-account-trigger]') || false;"#,
                    Vec::new(),
                )
                .await?;
            if guest.json() == true {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < focus_deadline,
                "focus did not return to the exact Hub account trigger"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_keeps_fabb_account_tasks_in_space(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        wait_for_service_worker(&driver).await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        let key = create_space(&driver, "Account task space").await?;
        await_url_containing(&driver, &format!("/space/{key}")).await?;
        let original = driver.current_url().await?;

        enter_guest(&driver).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut last;
        loop {
            let opened = driver
                .execute(
                    r#"const bar=document.querySelector('tonk-fab');
                       const root=bar?.shadowRoot;
                       const space=root?.querySelector('.space');
                       const account=root?.querySelector('.login');
                       if (!bar || !root || !space || !account || account.hidden) {
                         return {opened:false, bar:!!bar, root:!!root, space:!!space,
                           account:!!account, accountHidden:account?.hidden ?? null};
                       }
                       space.click();
                       account.click();
                       return {opened:true};"#,
                    Vec::new(),
                )
                .await?;
            last = opened.json().clone();
            if last["opened"].as_bool() == Some(true) {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the FABB account entry did not become available: {last}"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        driver.enter_default_frame().await?;
        wait_for_displayed(&driver, "#tonk-register[data-fabb-task]").await?;
        assert_eq!(driver.current_url().await?, original);
        let form = driver
            .execute(
                r#"const host = document.querySelector('#tonk-register[data-fabb-task]');
                   const field = host.querySelector('#tonk-register-email');
                   const sheet = host.querySelector('.fabb-task');
                   return {
                     label: field.labels[0]?.textContent.trim(),
                     focused: document.activeElement === field,
                     autocomplete: field.autocomplete,
                     width: sheet.getBoundingClientRect().width,
                     actionHidden: host.querySelector('#tonk-register-action').hidden,
                     cancel: host.querySelector('#tonk-register-dismiss').textContent
                   };"#,
                Vec::new(),
            )
            .await?;
        let form = form.json();
        anyhow::ensure!(
            form["label"] == "email address"
                && form["focused"] == true
                && form["autocomplete"] == "username webauthn"
                && form["width"]
                    .as_f64()
                    .is_some_and(|w| w > 0.0 && w <= 480.0)
                && form["actionHidden"] == true
                && form["cancel"] == "cancel",
            "contained account task: {form}"
        );

        driver
            .action_chain()
            .send_keys(Key::Escape)
            .perform()
            .await?;
        wait_for_absent(&driver, "#tonk-register").await?;
        assert_eq!(driver.current_url().await?, original);
        enter_guest(&driver).await?;
        let restored = driver
            .execute(
                r#"const bar=document.querySelector('tonk-fab');
                   return !!bar && !bar.hasAttribute('data-task-hosted') &&
                     !bar.hasAttribute('aria-busy');"#,
                Vec::new(),
            )
            .await?;
        anyhow::ensure!(
            restored.json() == true,
            "the FABB did not resume after cancellation"
        );
        driver.enter_default_frame().await?;

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_removes_registration_motion_when_reduced_motion_is_requested(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        wait_for_service_worker(&driver).await?;
        raise_cluster_from_hub(&driver, &env).await?;

        let normal = registration_motion_styles(&driver).await?;
        assert!(
            normal["row"]["transition"]
                .as_str()
                .is_some_and(|duration| duration != "0s"),
            "normal mode retains the authored row transition: {normal}"
        );

        ChromeDevTools::new(driver.handle.clone())
            .execute_cdp_with_params(
                "Emulation.setEmulatedMedia",
                serde_json::json!({
                    "features": [{ "name": "prefers-reduced-motion", "value": "reduce" }]
                }),
            )
            .await?;
        let reduced = registration_motion_styles(&driver).await?;
        for selector in ["cluster", "row", "action"] {
            assert_eq!(
                reduced[selector]["transition"], "0s",
                "{selector} transition must stop in reduced motion: {reduced}"
            );
        }
        assert_eq!(
            reduced["action"]["animation"], "none",
            "action animation must stop in reduced motion: {reduced}"
        );
        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_styles_account_activation_as_a_fabb_ceremony(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        let mut activation = env.tonk_web.join("activate")?;
        activation.set_query(Some("ucan=AA"));
        goto(&driver, activation.as_str()).await?;
        element(&driver, "tonk-activate #activate-confirm").await?;

        // A task page (gooey in-browser/PAGES.md): the ground, the 22px
        // logotype on the task's edge, and one 480px sheet starting 104px
        // down, its head 48px, its main action 36px at the right edge.
        driver.set_window_rect(0, 0, 1200, 900).await?;
        let desktop = driver
            .execute(
                r#"const page = document.querySelector('tonk-activate .fabb-page');
                    const task = document.querySelector('#activate-confirm').getBoundingClientRect();
                    const head = document.querySelector('#activate-confirm .fabb-task-head').getBoundingClientRect();
                    const logo = document.querySelector('.fabb-logo').getBoundingClientRect();
                    const action = document.querySelector('#activate-accept').getBoundingClientRect();
                    return {
                      page: getComputedStyle(page).backgroundColor,
                      sheet: getComputedStyle(document.querySelector('#activate-confirm')).backgroundColor,
                      taskWidth: Math.round(task.width),
                      taskTop: Math.round(task.top),
                      headHeight: Math.round(head.height),
                      logoHeight: Math.round(logo.height),
                      logoLeft: Math.round(logo.left),
                      taskLeft: Math.round(task.left),
                      actionHeight: Math.round(action.height),
                      actionRight: Math.round(action.right),
                      taskRight: Math.round(task.right),
                      heading: document.querySelector('#activate-confirm-title')?.textContent.trim(),
                      overflow: document.documentElement.scrollWidth > innerWidth
                    };"#,
                Vec::new(),
            )
            .await?;
        let desktop = desktop.json();
        assert_eq!(desktop["page"], "rgb(232, 230, 228)");
        assert_eq!(desktop["sheet"], "rgb(247, 246, 245)");
        assert_eq!(desktop["taskWidth"], 480);
        assert_eq!(desktop["taskTop"], 104);
        assert_eq!(desktop["headHeight"], 48);
        assert_eq!(desktop["logoHeight"], 22);
        assert_eq!(desktop["logoLeft"], desktop["taskLeft"]);
        assert_eq!(desktop["actionHeight"], 36);
        assert_eq!(
            desktop["actionRight"].as_i64().unwrap_or_default() + 16,
            desktop["taskRight"].as_i64().unwrap_or_default()
        );
        assert_eq!(desktop["heading"], "activate your account");
        assert_eq!(desktop["overflow"], false);

        let done = driver
            .execute(
                r#"document.querySelector('#activate-confirm').hidden = true;
                    document.querySelector('#activate-done').hidden = false;
                    const actions = document.querySelectorAll('#activate-done a, #activate-done button');
                    return {
                      heading: document.querySelector('#activate-done-title').textContent.trim(),
                      message: document.querySelector('#activate-done tonk-message')?.getAttribute('kind'),
                      actions: actions.length
                    };"#,
                Vec::new(),
            )
            .await?;
        assert_eq!(done.json()["heading"], "account activated");
        assert_eq!(done.json()["message"], "success");
        assert_eq!(done.json()["actions"], 0);

        driver.set_window_rect(0, 0, 390, 844).await?;
        let compact = driver
            .execute(
                r#"const task = document.querySelector('#activate-done').getBoundingClientRect();
                    return {
                      viewport: innerWidth,
                      taskWidth: Math.round(task.width),
                      taskTop: Math.round(task.top),
                      overflow: document.documentElement.scrollWidth > innerWidth
                    };"#,
                Vec::new(),
            )
            .await?;
        let compact = compact.json();
        let viewport = compact["viewport"].as_i64().unwrap_or_default();
        // Some browsers refuse to shrink a window below a floor of their
        // own (Chrome 152 headless clamps to 500px); the phone layout is
        // only what it claims to be at the width we asked for.
        if viewport > 390 {
            driver.quit().await?;
            return Ok(());
        }
        assert_eq!(compact["taskWidth"], viewport - 32);
        assert_eq!(compact["taskTop"], 84);
        assert_eq!(compact["overflow"], false);

        driver.quit().await?;
        Ok(())
    }

    /// The hub's chrome travels with its view, not with an injected
    /// stylesheet.
    ///
    /// `tonk-ui/styles.css` used to carry these rules and was handed to
    /// every sealed guest; they are now the `space` view's own
    /// `style: ui`, embedded by `with:src`. So the values asserted here
    /// can ONLY have arrived by the embed resolving and pointing the
    /// view's own `<link rel=stylesheet>` at the minted content — if it
    /// silently does nothing, the link keeps an empty `href`,
    /// `.hub-page` falls back to a transparent background and default
    /// text color, and this fails.
    ///
    /// `/settings` renders the same chrome and embeds the same style
    /// cross-view (`ui@space`), which is the arrangement that keeps one
    /// declaration dressing both pages.
    #[dialog_common::test]
    async fn it_dresses_the_hub_from_the_view_that_declares_its_style(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        wait_for_service_worker(&driver).await?;

        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        hub_style_applied(&driver).await?;
        let hub = driver
            .execute(
                r#"const page = document.querySelector('.hub-page');
                   const style = getComputedStyle(page);
                   const carriers = document.querySelectorAll('link[data-tonk-embed]');
                   return {
                     background: style.backgroundColor,
                     color: style.color,
                     dark: window.matchMedia('(prefers-color-scheme: dark)').matches,
                     carriers: carriers.length,
                     hrefs: [...carriers].map((link) => link.getAttribute('href')),
                     minted: document.querySelectorAll('link[data-tonk-embed-src]').length,
                   };"#,
                Vec::new(),
            )
            .await?;
        let hub = hub.json();
        // The page is `.tonk-hub`, which wears Tonk's look: the ground and
        // the ink `tonk-look.css` declares as light-dark pairs, so the
        // values to expect depend on the scheme the browser is actually
        // in. Pinning the light literals would fail on a dark runner for a
        // style that arrived perfectly well. Either way a transparent
        // background means the style never arrived at all.
        let (page, ink) = if hub["dark"] == true {
            ("rgb(24, 13, 18)", "rgb(247, 246, 245)")
        } else {
            ("rgb(232, 230, 228)", "rgb(56, 24, 42)")
        };
        assert_eq!(
            hub["background"], page,
            "the hub must wear the page token its view declares; got {hub}",
        );
        assert_eq!(
            hub["color"], ink,
            "the hub must wear the ink token its view declares; got {hub}",
        );
        // The author's own `<link rel=stylesheet>` is what carries the
        // style; the embed pass only fills in its `href`. So a carrier
        // whose href is not a blob URL means the pass ran and gave it
        // nothing, which is the failure the computed values above
        // would also catch but not name.
        assert!(
            hub["carriers"].as_u64().is_some_and(|count| count >= 1),
            "a view declares its `<link with:src>`; got {hub}",
        );
        assert!(
            hub["hrefs"].as_array().is_some_and(|hrefs| {
                hrefs
                    .iter()
                    .all(|href| href.as_str().is_some_and(|href| href.starts_with("blob:")))
            }),
            "the embed pass must point every carrier at minted content; got {hub}",
        );
        // Three contents: Tonk's look, the hub, and the view's own `ui`.
        // Every carrier of one content points at the same blob.
        let distinct = |page: &serde_json::Value| {
            page["hrefs"]
                .as_array()
                .map(|hrefs| {
                    hrefs
                        .iter()
                        .filter_map(|href| href.as_str())
                        .collect::<std::collections::BTreeSet<_>>()
                        .len()
                })
                .unwrap_or_default()
        };
        assert_eq!(
            distinct(hub),
            3,
            "one blob per content, however often the view re-renders; got {hub}",
        );

        // The settings route reads the same declaration cross-view.
        driver.enter_default_frame().await?;
        goto(&driver, env.tonk_web.join("settings")?.as_str()).await?;
        enter_hub(&driver).await?;
        hub_style_applied(&driver).await?;
        let settings = driver
            .execute(
                r#"const style = getComputedStyle(document.querySelector('.hub-page'));
                   const carriers = document.querySelectorAll('link[data-tonk-embed]');
                   return {
                     background: style.backgroundColor,
                     carriers: carriers.length,
                     hrefs: [...carriers].map((link) => link.getAttribute('href')),
                     minted: document.querySelectorAll('link[data-tonk-embed-src]').length,
                   };"#,
                Vec::new(),
            )
            .await?;
        let settings = settings.json();
        assert_eq!(
            settings["background"], page,
            "/settings embeds the same style as the hub (`ui@space`); got {settings}",
        );
        assert!(
            settings["hrefs"].as_array().is_some_and(|hrefs| {
                hrefs
                    .iter()
                    .all(|href| href.as_str().is_some_and(|href| href.starts_with("blob:")))
            }),
            "the cross-view embed must resolve to minted content; got {settings}",
        );
        assert_eq!(
            distinct(settings),
            3,
            "the cross-view embeds mint one blob per content, not a second copy; got {settings}",
        );

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_renders_the_responsive_hub_collection(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        wait_for_service_worker(&driver).await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        hub_style_applied(&driver).await?;

        wait_for_displayed(&driver, "[data-start-sheet]").await?;

        click(&driver, "[aria-controls=help-body]").await?;
        click(&driver, "[aria-controls=help-connect]").await?;
        let offsets = driver
            .execute(
                r#"const answer = document.querySelector('#help-connect p').getBoundingClientRect();
                   return [...document.querySelectorAll('.hub-help-q h3 button span')]
                     .map(label => Math.round(label.getBoundingClientRect().left - answer.left));"#,
                Vec::new(),
            )
            .await?;
        assert_eq!(offsets.json(), &serde_json::json!([0, 0, 0, 0, 0, 0]));

        driver.set_window_rect(0, 0, 1200, 900).await?;
        let desktop = driver
            .execute(
                r#"const top = document.querySelector('.hub-top').getBoundingClientRect();
                   const sheet = document.querySelector('[data-start-sheet]').getBoundingClientRect();
                   const line = document.querySelector('[data-start-sheet] .hub-line').getBoundingClientRect();
                   const mobile = getComputedStyle(document.querySelector('.mobile-nav'));
                   const logo = document.querySelector('.hub-logo').getBoundingClientRect();
                   const account = document.querySelector('.mobile-nav a[href="/settings"]');
                   return {
                     topWidth: Math.round(top.width),
                     sheetWidth: Math.round(sheet.width),
                     sheetLeft: Math.round(sheet.left),
                     lineHeight: Math.round(line.height),
                     logoHeight: Math.round(logo.height),
                     mobileDisplay: mobile.display,
                     accountHref: account?.getAttribute('href'),
                     newSpaceForms: document.querySelectorAll('[data-new-space]').length,
                     overflow: document.documentElement.scrollWidth > innerWidth,
                   };"#,
                Vec::new(),
            )
            .await?;
        let desktop = desktop.json();
        // One 480px column, centred: the top and the sheet share its edges.
        assert_eq!(desktop["topWidth"], 480, "{desktop}");
        assert_eq!(desktop["sheetWidth"], 480, "{desktop}");
        assert_eq!(desktop["sheetLeft"], (1200 - 480) / 2, "{desktop}");
        assert_eq!(desktop["lineHeight"], 48, "{desktop}");
        assert_eq!(desktop["logoHeight"], 22, "{desktop}");
        assert_eq!(desktop["mobileDisplay"], "none");
        assert_eq!(desktop["accountHref"], "/settings");
        assert_eq!(desktop["newSpaceForms"], 2);
        assert_eq!(desktop["overflow"], false);

        driver.set_window_rect(0, 0, 390, 844).await?;
        let mobile = driver
            .execute(
                r#"const viewport = innerWidth;
                   const nav = document.querySelector('.mobile-nav');
                   const navRect = nav.getBoundingClientRect();
                   const sheet = document.querySelector('[data-start-sheet]').getBoundingClientRect();
                   const visibleNew = [...document.querySelectorAll('[data-new-space]')]
                     .filter(element => element.getClientRects().length > 0);
                   return {
                     viewport,
                     viewportHeight: innerHeight,
                     navDisplay: getComputedStyle(nav).display,
                     navBottom: Math.round(navRect.bottom),
                     navItems: nav.querySelectorAll(':scope > a, :scope > space-create').length,
                     sheetLeft: Math.round(sheet.left),
                     sheetRight: Math.round(sheet.right),
                     visibleNew: visibleNew.length,
                     overflow: document.documentElement.scrollWidth > innerWidth,
                   };"#,
                Vec::new(),
            )
            .await?;
        let mobile = mobile.json();
        if mobile["viewport"].as_i64().unwrap_or_default() <= 600 {
            assert_eq!(mobile["navDisplay"], "none");
            assert_eq!(mobile["navItems"], 3);
            assert_eq!(mobile["visibleNew"], 0);
            assert_eq!(mobile["overflow"], false);
            // 16px at the sides.
            assert_eq!(mobile["sheetLeft"], 16, "{mobile}");
            assert_eq!(
                mobile["sheetRight"].as_i64().unwrap_or_default(),
                mobile["viewport"].as_i64().unwrap_or_default() - 16,
                "{mobile}"
            );
        }

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_places_space_actions_in_the_expanded_row(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        let before = space_keys(&driver).await?;
        submit_hub_wizard_with(&driver, "Layout notes").await?;
        let key = await_new_space(&driver, &before).await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        hub_style_applied(&driver).await?;
        let card = format!(".space-card[data-space-subject='{key}']");
        element(&driver, &card).await?;

        for width in [1200, 500] {
            driver.set_window_rect(0, 0, width, 844).await?;
            let layout = driver
                .execute(
                    r#"const card = document.querySelector(arguments[0]);
                   const row = card.querySelector('.hub-row-line.hub-toggle');
                   const main = row.querySelector('.hub-row-main').getBoundingClientRect();
                   const chevron = row.querySelector('.hub-chevron').getBoundingClientRect();
                   return {
                     toolbar: !!document.querySelector('.collection-heading, .collection-search'),
                     overflow: document.documentElement.scrollWidth > innerWidth,
                     separate: !row.querySelector('a, button'),
                     beside: chevron.left >= main.right,
                     rowHeight: Math.round(row.getBoundingClientRect().height),
                   };"#,
                    vec![serde_json::json!(card)],
                )
                .await?;
            let layout = layout.json();
            assert_eq!(layout["toolbar"], false);
            assert_eq!(layout["overflow"], false);
            assert_eq!(layout["separate"], true);
            assert_eq!(layout["beside"], true, "{layout}");
            if width == 1200 {
                assert_eq!(layout["rowHeight"], 48, "{layout}");
            }
        }
        click(&driver, &format!("{card} .hub-toggle")).await?;
        click(&driver, &format!("{card} [data-space-rename-open]")).await?;
        element(&driver, &format!("{card} [data-space-rename-input]")).await?;
        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_opens_a_hub_space_in_an_isolated_tab_and_preserves_the_row(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        let key = create_space(&driver, "Tab destination").await?;
        goto(
            &driver,
            env.tonk_web.join(&format!("space/{key}"))?.as_str(),
        )
        .await?;
        wait_for_space_view_displayed(&driver, ".workspace-shell").await?;
        driver.enter_default_frame().await?;
        let evaluate = format!("/api/repository/{key}/branch/main/evaluate");
        let installed = post_yaml(
            &driver,
            &evaluate,
            "library/install!:\n  component: tonk:library/notebook\n  time: 1.0\n",
        )
        .await?;
        assert_eq!(installed["status"], 200, "{installed}");
        goto(&driver, env.tonk_web.as_str()).await?;
        let hub = driver.window().await?;
        enter_hub(&driver).await?;
        let row = format!(".space-card[data-space-subject='{key}']");
        click(&driver, &format!("{row} .hub-toggle")).await?;
        let open = format!("{row} .hub-launch");
        let document = format!("{row} .hub-directory a[href$='/notebook/id%3Anotebook%2Fscratch']");
        let scratch = wait_for_displayed(&driver, &document).await?;
        assert_eq!(scratch.text().await?, "Scratch");
        let href = scratch
            .attr("href")
            .await?
            .context("notebook link has no href")?;
        let destination = env.tonk_web.join(&href)?;
        scratch.click().await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let tab = loop {
            if let Some(tab) = driver.windows().await?.into_iter().find(|tab| *tab != hub) {
                break tab;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "no space tab opened"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        driver.switch_to_window(tab).await?;
        await_url_containing(&driver, destination.path()).await?;
        assert_eq!(driver.current_url().await?, destination);
        assert_eq!(
            driver
                .execute("return window.opener === null", vec![])
                .await?
                .json(),
            true
        );
        wait_for_space_view_displayed(&driver, "tonk-notebook[title='Scratch']").await?;
        driver.close_window().await?;
        driver.switch_to_window(hub).await?;
        assert_eq!(driver.current_url().await?.path(), "/");
        driver.execute("window.open = () => null", vec![]).await?;
        enter_hub(&driver).await?;
        click(&driver, &open).await?;
        driver.enter_default_frame().await?;
        wait_for_displayed(&driver, "dialog.tonk-open[open] .tonk-open__cancel")
            .await?
            .click()
            .await?;
        assert_eq!(driver.current_url().await?.path(), "/");
        enter_hub(&driver).await?;
        wait_for_displayed(&driver, &format!("{row} .hub-toggle[aria-expanded=true]")).await?;
        driver.quit().await?;
        Ok(())
    }

    /// A bare `/join` stays put and takes a pasted link from any host. The
    /// paste joins in place: a link that is not one is refused on the
    /// page, and one that does not redeem shows the join's failure, with
    /// the seed never entering the address bar.
    #[dialog_common::test]
    async fn it_joins_a_link_pasted_on_a_bare_join_visit(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        wait_for_service_worker(&driver).await?;

        goto(&driver, env.tonk_web.join("join")?.as_str()).await?;
        // The guest can lay out its input before the top-level loading overlay clears.
        element(&driver, "#tonk-boot")
            .await?
            .wait_until()
            .not_displayed()
            .await?;
        enter_guest(&driver).await?;
        let input = wait_for_displayed(&driver, "join-paste input[name=link]").await?;
        input.click().await?;
        input.send_keys("not a link").await?;
        element(&driver, "join-paste button[type=submit]")
            .await?
            .click()
            .await?;
        wait_for_text_containing(&driver, "[data-join-paste-error]", "isn’t a link").await?;

        // A ticket link on a host that does not exist: the claim cannot
        // reach it, so the join fails where it was pasted.
        let seed = bs58::encode([6u8; 32]).into_string();
        let link = format!(
            "https://sync.invalid.test/space/did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK#{seed}"
        );
        let input = wait_for_displayed(&driver, "join-paste input[name=link]").await?;
        input.clear().await?;
        input.send_keys(&link).await?;
        element(&driver, "join-paste button[type=submit]")
            .await?
            .click()
            .await?;
        element(&driver, ".join-closed").await?;
        element(&driver, "join-paste input[name=link]").await?;

        // The address bar is the top page's, outside the guest.
        driver.enter_default_frame().await?;
        let here = driver.current_url().await?;
        assert_eq!(here.path(), "/join", "a paste joins in place");
        assert!(
            !here.as_str().contains(&seed),
            "the pasted seed never enters the address bar: {here}"
        );

        driver.quit().await?;
        Ok(())
    }

    /// A ticket link to a space this device does not have fails on the
    /// space route as a task page: the failure sheet sits under the
    /// logotype, centred with it, at desktop and at phone width.
    #[dialog_common::test]
    async fn it_centres_a_failed_join_on_the_space_route(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        wait_for_service_worker(&driver).await?;
        let seed = bs58::encode([7u8; 32]).into_string();
        let link = env.tonk_web.join(&format!(
            "space/did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK#{seed}"
        ))?;

        for (width, height) in [(1280, 900), (390, 844)] {
            driver.enter_default_frame().await?;
            driver.set_window_rect(0, 0, width, height).await?;
            goto(&driver, link.as_str()).await?;
            enter_guest(&driver).await?;
            element(&driver, ".space-join .join-closed").await?;
            let layout = driver
                .execute(
                    r#"
                    const box = (selector) => {
                      const rect = document.querySelector(selector).getBoundingClientRect();
                      return { left: rect.left, centre: rect.left + rect.width / 2, width: rect.width };
                    };
                    return {
                      viewport: document.documentElement.clientWidth,
                      sheet: box('.space-join .join-closed'),
                      top: box('.space-join .fabb-top'),
                    };
                    "#,
                    vec![],
                )
                .await?;
            let layout = layout.json();
            let viewport = layout["viewport"].as_f64().unwrap_or_default();
            let sheet = layout["sheet"]["centre"].as_f64().unwrap_or_default();
            let top = layout["top"]["centre"].as_f64().unwrap_or_default();
            anyhow::ensure!(
                (sheet - viewport / 2.0).abs() < 2.0 && (sheet - top).abs() < 2.0,
                "at {width}px the failure sheet is centred under the logotype: {layout}"
            );
        }

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_signs_back_into_the_same_account_after_signing_out(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, EMAIL).await?;
        let retained = create_space_awaiting_remote(&driver, "Same Account Draft", false).await?;
        let profiles = get_json(&driver, "/api/profiles").await?;
        let active_before = successful_body("profiles before sign-out", &profiles)["active"]
            .as_str()
            .context("profiles omitted the active profile")?
            .to_string();
        let root = get_json(&driver, "/api/identity/root").await?;
        let root_before = successful_body("root before sign-out", &root)["rootDid"]
            .as_str()
            .context("root status omitted rootDid")?
            .to_string();
        let devices = get_json(&driver, "/api/account/devices").await?;
        let device_count_before = successful_body("devices before sign-out", &devices)
            .as_array()
            .context("device list was not an array")?
            .len();

        open_hub_settings(&driver, &env).await?;
        click(&driver, "[data-sign-out-open]").await?;
        driver.enter_default_frame().await?;
        let before_sign_out = driver
            .execute("return performance.timeOrigin", Vec::new())
            .await?
            .json()
            .clone();
        enter_hub(&driver).await?;
        click(&driver, "[data-sign-out-submit]").await?;
        // Signing out rebuilds the page on a rootless local profile so the
        // signed-out account's spaces are preserved but no longer displayed.
        wait_for_top_reload(&driver, &before_sign_out, "sign-out").await?;
        let profiles = get_json(&driver, "/api/profiles").await?;
        assert_ne!(
            successful_body("profiles immediately after sign-out", &profiles)["active"],
            active_before,
            "sign-out must leave the retained account profile inactive"
        );
        assert!(
            !space_keys(&driver).await?.contains(&retained),
            "the post-sign-out Hub must not display the account profile's spaces"
        );
        raise_cluster_from_hub(&driver, &env).await?;

        run_cluster_login(&driver, EMAIL).await?;
        // The trigger wears the account's name, not its address; the
        // address is on the settings page.
        let signed_in = async {
            enter_hub(&driver).await?;
            wait_for_text_without(&driver, "[data-account-trigger]", "add an account").await?;
            driver.enter_default_frame().await?;
            open_hub_settings(&driver, &env).await?;
            wait_for_text_containing(&driver, "[data-settings-email]", EMAIL).await?;
            driver.enter_default_frame().await?;
            Ok::<(), anyhow::Error>(())
        };
        if let Err(wait_error) = signed_in.await {
            driver.enter_default_frame().await?;
            let mode = String::from("hub");
            let error = get_json(&driver, "/api/account").await?.to_string();
            // Whether the worker still answers at all separates a state
            // bug from a wedged worker.
            let health = driver
                .execute_async(
                    r#"const done = arguments[arguments.length - 1];
                       const timer = setTimeout(() => done({ timedOut: true }), 3000);
                       fetch("/api/health")
                           .then(async r => { clearTimeout(timer); done({ status: r.status, body: await r.text() }); })
                           .catch(e => { clearTimeout(timer); done({ error: String(e) }); });"#,
                    vec![],
                )
                .await
                .map(|value| value.json().clone());
            eprintln!("PROBE /api/health: {health:?}");
            let answer = get_json(&driver, "/api/account").await;
            eprintln!("PROBE /api/account: {answer:?}");
            let answer = account_summary(&driver).await;
            eprintln!("PROBE account summary: {answer:?}");
            dump_browser_log(&driver, &env).await;
            return Err(wait_error).context(format!(
                "same-account re-login stopped in mode {mode:?}: {error:?}"
            ));
        }

        let summary = account_summary(&driver).await?;
        assert_eq!(
            successful_body("account summary after re-login", &summary)["email"],
            EMAIL
        );
        let devices = get_json(&driver, "/api/account/devices").await?;
        let devices = successful_body("device list after re-login", &devices)
            .as_array()
            .context("device list was not an array")?;
        assert_eq!(
            devices.len(),
            device_count_before,
            "re-login must not duplicate the device"
        );
        let profiles = get_json(&driver, "/api/profiles").await?;
        assert_eq!(
            successful_body("profiles after re-login", &profiles)["active"],
            active_before,
            "same-account login must keep the active profile"
        );
        let root = get_json(&driver, "/api/identity/root").await?;
        assert_eq!(
            successful_body("root after re-login", &root)["rootDid"],
            root_before,
            "same-account login must keep its historical root"
        );
        assert!(
            space_keys(&driver).await?.contains(&retained),
            "same-account login must retain the profile's local space catalogue"
        );

        driver.quit().await?;
        Ok(())
    }

    /// A taken address is routed, not refused.
    ///
    /// Creation used to be chosen before the address was known, so
    /// typing one that already had an account ran creation against it
    /// and failed at the end — after the custody passkey existed. The
    /// cost was an orphaned credential in the authenticator per attempt,
    /// and the recovery was to retype and try again.
    ///
    /// The lookup answers first now, and the answer picks the ceremony:
    /// an address someone holds offers sign-in. Nothing is minted for
    /// the wrong one.
    #[dialog_common::test]
    async fn it_offers_sign_in_for_a_taken_address_without_minting(
        env: TestEnvironment,
    ) -> Result<()> {
        let existing_email = "existing@example.com";
        let available_email = "available@example.com";

        let creator = driver_with_prf(&env).await?;
        sign_up(&creator, &env, existing_email).await?;
        creator.quit().await?;

        let (driver, authenticator_id) = driver_with_prf_authenticator(&env).await?;
        wait_for_service_worker(&driver).await?;
        raise_cluster_from_hub(&driver, &env).await?;

        // The taken address offers sign-in...
        type_into_register_dialog(&driver, existing_email).await?;
        await_register_action(&driver, "sign in with passkey").await?;
        assert_eq!(
            credential_count(&driver, &authenticator_id).await?,
            0,
            "an address that already has an account must mint nothing",
        );

        // ...and editing to a free one offers creation, in the same
        // cluster, with nothing to undo in between.
        type_into_register_dialog(&driver, available_email).await?;
        await_register_action(&driver, "make account").await?;
        assert_eq!(
            credential_count(&driver, &authenticator_id).await?,
            0,
            "changing the address must not have minted anything either",
        );

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_begins_only_one_registration_action_per_offered_step(
        env: TestEnvironment,
    ) -> Result<()> {
        let (driver, authenticator) = driver_with_prf_authenticator(&env).await?;
        wait_for_service_worker(&driver).await?;
        raise_cluster_from_hub(&driver, &env).await?;
        type_into_register_dialog(&driver, "one-action@example.com").await?;
        await_register_action(&driver, "make account").await?;

        click_register_action(&driver).await?;
        element(&driver, "#tonk-register-name")
            .await?
            .send_keys("One Action")
            .await?;

        driver
            .execute(
                r#"const action = document.querySelector('#tonk-register-action');
                   const name = document.querySelector('#tonk-register-name');
                   action.click();
                   name.dispatchEvent(new KeyboardEvent('keydown', {
                     key: 'Enter', bubbles: true, cancelable: true
                   }));"#,
                Vec::new(),
            )
            .await?;
        await_credential_count(&driver, &authenticator, 1).await?;
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(
            credential_count(&driver, &authenticator).await?,
            1,
            "click and Enter in one turn must begin one passkey ceremony"
        );

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_retries_the_committed_address_after_a_failed_passkey_ceremony(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        wait_for_service_worker(&driver).await?;
        raise_cluster_from_hub(&driver, &env).await?;

        driver
            .execute(
                r#"window.__registerCreateCalls = 0;
                   Object.defineProperty(navigator.credentials, 'create', {
                     configurable: true,
                     value: () => {
                       window.__registerCreateCalls += 1;
                       return Promise.reject(new DOMException(
                         'controlled passkey rejection', 'NotAllowedError'
                       ));
                     }
                   });"#,
                Vec::new(),
            )
            .await?;

        let email = "retry-committed@example.com";
        type_into_register_dialog(&driver, email).await?;
        await_register_action(&driver, "make account").await?;
        click(&driver, "#tonk-register-action").await?;
        type_into_settled_row(&driver, "display name", "Retry Name").await?;
        await_register_action(&driver, "make account").await?;

        let first = driver
            .execute(
                r#"return {
                     calls: window.__registerCreateCalls,
                     row: (document.querySelector('#tonk-register-email-row')?.textContent || '').trim(),
                     status: (document.querySelector('#tonk-register-status')?.textContent || '').trim()
                   };"#,
                Vec::new(),
            )
            .await?;
        assert_eq!(first.json()["calls"], 1);
        assert!(
            first.json()["row"]
                .as_str()
                .is_some_and(|row| row.contains(email)),
            "the committed email receipt must remain visible: {}",
            first.json()
        );

        driver
            .execute(
                r#"const action = document.querySelector('#tonk-register-action');
                   action.click();
                   action.click();"#,
                Vec::new(),
            )
            .await?;
        await_register_action(&driver, "make account").await?;
        let retried = driver
            .execute(
                r#"return {
                     calls: window.__registerCreateCalls,
                     row: (document.querySelector('#tonk-register-email-row')?.textContent || '').trim(),
                     status: (document.querySelector('#tonk-register-status')?.textContent || '').trim()
                   };"#,
                Vec::new(),
            )
            .await?;
        assert_eq!(
            retried.json()["calls"],
            2,
            "a sequential retry must run once, while its duplicate pending click is ignored"
        );
        assert!(
            retried.json()["row"]
                .as_str()
                .is_some_and(|row| row.contains(email)),
            "the retry must retain the original address receipt: {}",
            retried.json()
        );
        assert_ne!(
            retried.json()["status"],
            "Enter the address you want to use.",
            "retry must read the committed address after the live input is gone"
        );

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_submits_activation_once_while_the_request_is_pending(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        let mut activation = env.tonk_web.join("activate")?;
        activation.set_query(Some("ucan=AA"));
        goto(&driver, activation.as_str()).await?;
        element(&driver, "#activate-accept").await?;

        let count = driver
            .execute_async(
                r#"const done = arguments[arguments.length - 1];
                   const original = window.fetch;
                   let requests = 0;
                   window.fetch = (...args) => {
                     const url = String(args[0]?.url || args[0]);
                     if (url.includes('/ucan/')) {
                       requests += 1;
                       return new Promise(() => {});
                     }
                     return original(...args);
                   };
                   const accept = document.querySelector('#activate-accept');
                   const label = accept.textContent;
                   accept.click();
                   accept.click();
                   // A quick answer never flickers: the words change only
                   // past 400ms, and the button keeps its width.
                   const width = accept.getBoundingClientRect().width;
                   const early = accept.textContent;
                   setTimeout(() => done({
                     requests,
                     early,
                     label,
                     waiting: accept.textContent,
                     busy: accept.getAttribute('aria-busy'),
                     disabled: accept.getAttribute('aria-disabled'),
                     sameWidth: accept.getBoundingClientRect().width === width,
                     section: document.querySelector('#activate-confirm')?.getAttribute('aria-busy')
                   }), 600);"#,
                Vec::new(),
            )
            .await?;
        let count = count.json();
        assert_eq!(count["requests"], 1, "activation must post once");
        assert_eq!(count["early"], count["label"]);
        assert_eq!(count["waiting"], "activating");
        assert_eq!(count["busy"], "true");
        assert_eq!(count["disabled"], "true");
        assert_eq!(count["sameWidth"], true);
        assert_eq!(count["section"], "true");

        driver.quit().await?;
        Ok(())
    }

    /// Not mine answers the link without activating: nothing is posted,
    /// and the page says the account stays as it was.
    #[dialog_common::test]
    async fn it_leaves_the_account_unactivated_when_the_link_is_not_mine(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        let mut activation = env.tonk_web.join("activate")?;
        activation.set_query(Some("ucan=AA"));
        goto(&driver, activation.as_str()).await?;
        element(&driver, "#activate-not-mine").await?;

        let answer = driver
            .execute_async(
                r#"const done = arguments[arguments.length - 1];
                   const original = window.fetch;
                   let requests = 0;
                   window.fetch = (...args) => {
                     if (String(args[0]?.url || args[0]).includes('/ucan/')) requests += 1;
                     return original(...args);
                   };
                   document.querySelector('#activate-not-mine').click();
                   document.querySelector('#activate-accept').click();
                   setTimeout(() => done({
                     requests,
                     shown: !document.querySelector('#activate-not-mine-done').hidden,
                     confirm: !document.querySelector('#activate-confirm').hidden,
                     message: document.querySelector('#activate-not-mine-done tonk-message').textContent,
                     focused: document.activeElement?.matches('#activate-not-mine-done tonk-message')
                   }), 300);"#,
                Vec::new(),
            )
            .await?;
        let answer = answer.json();
        assert_eq!(answer["requests"], 0, "not mine must not activate");
        assert_eq!(answer["shown"], true);
        assert_eq!(answer["confirm"], false);
        assert_eq!(
            answer["message"],
            "Nothing changed. You can ignore the email."
        );
        assert_eq!(answer["focused"], true);

        driver.quit().await?;
        Ok(())
    }

    fn tonk_bin() -> PathBuf {
        let path = std::env::var_os("TONK_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                // Runtime variable first: under the `tests-e2e` archive
                // the compile-time path names the Nix build sandbox.
                let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
                    .unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_string());
                PathBuf::from(manifest_dir)
                    .join("../..")
                    .join("target/debug/tonk")
            });
        assert!(
            path.is_file(),
            "tonk binary not found at {}; build it with `cargo build -p tonk-cli` or set TONK_BIN",
            path.display()
        );
        path
    }

    fn tonk_command_in(env: &TestEnvironment, profile: &TempDir) -> Command {
        let mut command = tonk_command(profile);
        // Trust this harness's Caddy root specifically. A process-wide
        // SSL_CERT_FILE would be whichever concurrent harness wrote it
        // last, leaving this child unable to reach its own origin.
        if let Some(ca) = &env.ca_certificate {
            command.env("SSL_CERT_FILE", ca);
        }
        command
    }

    fn tonk_command(profile: &TempDir) -> Command {
        let mut command = Command::new(tonk_bin());
        command
            .current_dir(profile.path())
            .env("HOME", profile.path())
            .env("XDG_DATA_HOME", profile.path().join("data"))
            .env("TONK_SPACES_STATE", profile.path().join("spaces"))
            .env("TONK_TELEMETRY_STATE", profile.path().join("telemetry"))
            .env("TONK_UPDATE_STATE", profile.path().join("update"))
            .env("TONK_NO_UPDATE_CHECK", "1")
            .env("DO_NOT_TRACK", "1")
            .env("NO_PROXY", "127.0.0.1,localhost,tonk.network")
            .env_remove("TONK_TELEMETRY")
            .env_remove("TONK_SPACE")
            .env_remove("TONK_UNSAFE_ALLOW_DEVICE_ROOT");
        command
    }

    struct CliOutput {
        status: ExitStatus,
        stdout: String,
        stderr: String,
    }

    async fn run_cli(
        env: &TestEnvironment,
        profile: &TempDir,
        args: &[String],
    ) -> Result<CliOutput> {
        // Bounded like `finish_link`: a CLI that hangs must fail the
        // test that ran it, not hold the suite until the job timeout.
        // `kill_on_drop` is what actually reaps the child when the
        // timeout drops the future — `output()` alone would leave it
        // running.
        let output = tokio::time::timeout(
            Duration::from_secs(120),
            tonk_command_in(env, profile)
                .args(args)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| anyhow!("timed out waiting for `tonk {}`", args.join(" ")))??;
        Ok(CliOutput {
            status: output.status,
            stdout: String::from_utf8(output.stdout)?,
            stderr: String::from_utf8(output.stderr)?,
        })
    }

    async fn finish_link(
        child: &mut Child,
        stdout: &mut BufReader<tokio::process::ChildStdout>,
        stderr: &mut tokio::process::ChildStderr,
        prefix: String,
    ) -> Result<CliOutput> {
        let mut stdout_rest = String::new();
        let mut stderr_text = String::new();
        let completion = async {
            let (status, _, _) = tokio::try_join!(
                child.wait(),
                async {
                    loop {
                        let mut line = String::new();
                        if stdout.read_line(&mut line).await? == 0 {
                            break;
                        }
                        stdout_rest.push_str(&line);
                    }
                    Ok::<(), std::io::Error>(())
                },
                async {
                    let mut reader = BufReader::new(stderr);
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await? == 0 {
                            break;
                        }
                        stderr_text.push_str(&line);
                    }
                    Ok::<(), std::io::Error>(())
                },
            )?;
            Ok::<_, std::io::Error>(status)
        };
        match tokio::time::timeout(Duration::from_secs(60), completion).await {
            Ok(result) => {
                let status = result?;
                Ok(CliOutput {
                    status,
                    stdout: format!("{prefix}{stdout_rest}"),
                    stderr: stderr_text,
                })
            }
            Err(_) => {
                child.kill().await?;
                Err(anyhow!(
                    "timed out waiting for CLI completion; stdout={stdout_rest}; stderr={stderr_text}"
                ))
            }
        }
    }

    /// Await a fact appearing on a branch, by SUBSCRIPTION rather than
    /// by polling.
    ///
    /// `POST .../query` with `Accept: text/event-stream` opens a live
    /// subscription: a `snapshot` frame with what already matches, then
    /// an `update` frame for every change. The browser holds it open and
    /// resolves as soon as a frame satisfies `predicate`, so the test
    /// waits on the same notification the app does instead of asking
    /// again on a timer.
    ///
    /// `timeout_ms` bounds the wait so a fact that never arrives fails
    /// with a message rather than hanging the suite. That is a deadline,
    /// not an interval: nothing re-checks on a clock.
    async fn await_subscription(
        driver: &WebDriver,
        path: &str,
        query: serde_json::Value,
        predicate: &str,
        timeout_ms: u64,
    ) -> Result<serde_json::Value> {
        let result = driver
            .execute_async(
                r#"
                const [path, query, predicateSource, timeoutMs, done] = [
                    arguments[0], arguments[1], arguments[2], arguments[3],
                    arguments[arguments.length - 1],
                ];
                const matches = new Function("frame", predicateSource);
                let settled = false;
                const settle = (value) => {
                    if (settled) return;
                    settled = true;
                    try { controller.abort(); } catch (_) {}
                    done(value);
                };
                const controller = new AbortController();
                const timer = setTimeout(
                    () => settle({ error: "timed out waiting for the subscription" }),
                    timeoutMs,
                );
                fetch(path, {
                    method: "POST",
                    headers: {
                        "content-type": "application/json",
                        accept: "text/event-stream",
                    },
                    body: JSON.stringify(query),
                    signal: controller.signal,
                }).then(async (response) => {
                    if (!response.ok) {
                        return settle({ error: "subscribe failed: " + response.status });
                    }
                    const reader = response.body.getReader();
                    const decoder = new TextDecoder();
                    let buffer = "";
                    for (;;) {
                        const { value, done: finished } = await reader.read();
                        if (finished) {
                            return settle({ error: "the subscription ended early" });
                        }
                        buffer += decoder.decode(value, { stream: true });
                        let cut;
                        while ((cut = buffer.indexOf("\n\n")) !== -1) {
                            const chunk = buffer.slice(0, cut);
                            buffer = buffer.slice(cut + 2);
                            const line = chunk
                                .split("\n")
                                .find((l) => l.startsWith("data:"));
                            if (!line) continue;
                            let frame;
                            try {
                                frame = JSON.parse(line.slice(5).trim());
                            } catch (_) {
                                continue;
                            }
                            if (matches(frame)) {
                                clearTimeout(timer);
                                return settle({ frame });
                            }
                        }
                    }
                }).catch((error) => {
                    if (!settled) settle({ error: String(error) });
                });
                "#,
                vec![
                    serde_json::json!(path),
                    query,
                    serde_json::json!(predicate),
                    serde_json::json!(timeout_ms),
                ],
            )
            .await?;
        let value = result.json().clone();
        if let Some(error) = value.get("error").and_then(|e| e.as_str()) {
            return Err(anyhow!("{error} (subscribing to {path})"));
        }
        Ok(value["frame"].clone())
    }

    /// The `account/check-email` claim, in the shape the registration
    /// form dispatches it.
    fn check_email_claim_json(email: &str) -> serde_json::Value {
        serde_json::json!({
            "claims": [{
                "op": "assert",
                "application": {
                    "predicate": {
                        "kind": "transient",
                        "concept": {
                            "description": "Ask whether an address is registered.",
                            "with": {
                                "email": {
                                    "the": "xyz.tonk.command.check-email/email",
                                    "as": "Text"
                                }
                            }
                        }
                    },
                    "parameters": { "email": email }
                }
            }]
        })
    }

    /// Asking about an address answers on the overlay, and the answer
    /// says which of create / sign-in the form should offer.
    ///
    /// The unit tests cover the status mapping with no service in sight.
    /// This is the part they cannot see: the command decodes, the lookup
    /// reaches a real access service, and the answer lands somewhere the
    /// form can subscribe to.
    #[dialog_common::test]
    async fn it_answers_whether_an_address_is_registered(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        // These calls are `fetch` FROM THE PAGE, answered by the service
        // worker — so a page has to be loaded and the worker has to be
        // controlling it. Without that the request leaves for the static
        // server, which has no `/api/*` and answers 405.
        driver.goto(env.tonk_web.as_str()).await?;
        wait_for_service_worker(&driver).await?;
        // A profile exists from first boot, so nothing has to be signed
        // in for the form to ask this.
        get_json(&driver, "/api/profile").await?;

        let unknown = "nobody-has-this@example.com";
        let dispatched = post_json(
            &driver,
            "/api/repository/profile:tonk/branch/main/transact",
            check_email_claim_json(unknown),
        )
        .await?;
        successful_body("dispatch account/check-email", &dispatched);

        let answered = await_email_status(&driver, unknown).await?;
        assert_eq!(
            answered, "unregistered",
            "an address nobody registered is the create-an-account branch",
        );

        // Now one that IS registered: the same question, the other
        // answer, so the form offers sign-in instead of a ceremony that
        // would fail at the end.
        let taken = "taken@example.com";
        sign_up(&driver, &env, taken).await?;
        let dispatched = post_json(
            &driver,
            "/api/repository/profile:tonk/branch/main/transact",
            check_email_claim_json(taken),
        )
        .await?;
        successful_body("dispatch account/check-email", &dispatched);

        let answered = await_email_status(&driver, taken).await?;
        assert_eq!(
            answered, "active",
            "a registered address is the sign-in branch, not a second signup",
        );

        driver.quit().await?;
        Ok(())
    }

    /// Read the overlay answer for `address`, waiting for the row that
    /// names it rather than whichever row happens to be there.
    async fn await_email_status(driver: &WebDriver, address: &str) -> Result<String> {
        let endpoint = format!(
            "/api/repository/profile:tonk/branch/{}/query",
            active_branch(driver).await?
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let rows = post_json(
                driver,
                &endpoint,
                tonk_worker::helpers::email_status_wire_query(),
            )
            .await?;
            if let Some(found) = rows["body"].as_array().and_then(|rows| {
                rows.iter().find(|row| {
                    row["address"].as_str() == Some(address)
                        || row["fields"]["address"].as_str() == Some(address)
                })
            }) {
                let state = found["state"]
                    .as_str()
                    .or_else(|| found["fields"]["state"].as_str())
                    .unwrap_or_default();
                // `checking` is the question being asked, not an answer
                // to it: the handler writes it before the lookup runs so
                // the form can say it is working. Returning it would
                // report whatever was read first rather than what the
                // address turned out to be.
                if !state.is_empty() && state != tonk_schema::email_state::CHECKING {
                    return Ok(state.to_owned());
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!("no email-status answer for {address}: {rows}"));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// The Hub's own wizard creates a local-only space before anyone
    /// registers.
    ///
    /// Every other test here builds the claim in Rust, which skips the
    /// form entirely — so a hidden input that prefills a remote is
    /// invisible to them. This one submits the real wizard, which is how
    /// `<tonk-default-remote auto>` went on wiring `origin + /ucan/`
    /// onto spaces created with no account: the form supplied a remote,
    /// the worker honoured it as a deliberate choice, and the gate that
    /// keeps a space local never got a say. The space then synced to a
    /// service that refuses to serve it.
    #[dialog_common::test]
    async fn it_creates_exactly_one_space_from_the_collection_card(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        driver.goto(env.tonk_web.as_str()).await?;
        let before = space_keys(&driver).await?;
        enter_hub(&driver).await?;
        open_hub_create(&driver).await?;
        let form = "space-create[data-inline] form[data-space-create-form]";
        wait_for_displayed(&driver, &format!("{form} input[name=name]")).await?;
        element(&driver, &format!("{form} input[name=name]"))
            .await?
            .send_keys("One card creation")
            .await?;
        click(&driver, &format!("{form} [data-space-create-submit]")).await?;
        // The hub stays: the receipt says what was made.
        wait_for_text_containing(&driver, "[data-hub-receipt]", "made").await?;
        driver.enter_default_frame().await?;
        // Both handlers finish asynchronously; allow a second creation to surface.
        tokio::time::sleep(Duration::from_secs(3)).await;
        let after = space_keys(&driver).await?;
        let created: Vec<_> = after.iter().filter(|key| !before.contains(key)).collect();
        assert_eq!(created.len(), 1, "one card submit created: {created:?}");
        driver.quit().await?;
        Ok(())
    }

    /// SPACE-14: the Hub creates one independently identified copy.
    #[dialog_common::test]
    async fn it_duplicates_a_space_from_the_expanded_row(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        driver.goto(env.tonk_web.as_str()).await?;
        let source = create_space(&driver, "Original space").await?;
        await_url_containing(&driver, &format!("/space/{source}")).await?;
        let before = space_keys(&driver).await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        let card = format!(".space-card[data-space-subject='{source}']");
        click(&driver, &format!("{card} .hub-toggle")).await?;
        click(&driver, &format!("{card} [data-space-duplicate-open]")).await?;
        let form = format!("{card} [data-space-duplicate]");
        let input = wait_for_displayed(&driver, &format!("{form} input[name=name]")).await?;
        assert_eq!(
            input.value().await?.as_deref(),
            Some("Copy of Original space")
        );
        click(&driver, &format!("{form} [data-space-create-submit]")).await?;
        wait_for_text_containing(&driver, "[data-hub-receipt]", "made Copy of Original space")
            .await?;
        let copied = await_new_space(&driver, &before).await?;
        enter_hub(&driver).await?;
        wait_for_displayed(
            &driver,
            &format!(".hub-row[data-space-subject='{copied}'][data-open] .hub-launch"),
        )
        .await?;
        driver.enter_default_frame().await?;
        let after = space_keys(&driver).await?;
        let created: Vec<_> = after.iter().filter(|key| !before.contains(key)).collect();
        assert_eq!(
            created.len(),
            1,
            "one duplicate submit must create one space"
        );
        assert_ne!(created[0], &source);
        assert!(after.contains(&source), "the original must remain");
        assert_eq!(
            driver.current_url().await?.path(),
            "/",
            "duplicating keeps the hub open"
        );
        driver.quit().await?;
        Ok(())
    }

    /// SPACE-17: a URL naming a branch the space lacks offers to make it.
    ///
    /// `/space/{branch}@{did}` opens that branch. One the space does not
    /// have shows the branch panel (not the "still arriving" panel a branch
    /// with no library would otherwise fall into), and opening it makes
    /// nothing. "branch off main" makes it from main: the panel goes and the
    /// space's own view renders on the new branch.
    #[dialog_common::test]
    async fn it_makes_a_branch_a_url_names_from_the_panel(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        driver.goto(env.tonk_web.as_str()).await?;
        let key = create_space(&driver, "Branching").await?;
        let did = if key.starts_with("did:key:") {
            key.clone()
        } else {
            format!("did:key:{key}")
        };
        let name_on = |branch: &'static str| {
            let driver = driver.clone();
            let did = did.clone();
            async move {
                driver.enter_default_frame().await?;
                let rows = post_json(
                    &driver,
                    &format!("/api/repository/{did}/branch/{branch}/query"),
                    serde_json::json!({
                        "predicate": { "with": { "name": {
                            "the": "xyz.tonk.repo/name", "as": "Text", "cardinality": "one"
                        } } },
                        "terms": { "this": did, "name": { "?": { "name": "name" } } }
                    }),
                )
                .await?;
                Ok::<_, anyhow::Error>(
                    rows["body"][0]["fields"]["name"]
                        .as_str()
                        .map(str::to_owned),
                )
            }
        };

        driver
            .goto(env.tonk_web.join(&format!("space/draft@{did}"))?.as_str())
            .await?;
        enter_guest(&driver).await?;
        wait_for_displayed(&driver, ".branch-missing").await?;
        wait_for_text_containing(
            &driver,
            ".branch-missing .space-unknown-statement",
            "no branch draft",
        )
        .await?;
        let arriving = driver
            .execute(
                r#"return [...document.querySelectorAll('.space-unknown:not(.branch-missing)')]
                       .some((panel) => panel.getBoundingClientRect().height > 0);"#,
                Vec::new(),
            )
            .await?;
        assert_eq!(
            arriving.json().as_bool(),
            Some(false),
            "the space is here; only the branch is missing"
        );
        assert_eq!(
            name_on("draft").await?,
            None,
            "opening the URL made nothing"
        );

        enter_guest(&driver).await?;
        click(&driver, ".branch-missing button[value=\"main\"]").await?;
        wait_for_absent(&driver, ".branch-missing").await?;
        wait_for_space_view_displayed(&driver, ".blank-canvas").await?;
        assert_eq!(
            name_on("draft").await?.as_deref(),
            Some("Branching"),
            "the branch starts from main"
        );

        driver.quit().await?;
        Ok(())
    }

    /// Serve `files` (path → body) over plain HTTP on a loopback port,
    /// as some other site would, and return the base URL. Every response
    /// allows any origin to read it: a seed is fetched by the service
    /// worker, cross-origin, and a server that does not say so cannot be
    /// read at all.
    fn serve_cross_origin(files: Vec<(&'static str, String)>) -> Result<String> {
        use std::io::{BufRead as _, BufReader, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let base = format!("http://{}", listener.local_addr()?);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let Ok(clone) = stream.try_clone() else {
                    continue;
                };
                let mut reader = BufReader::new(clone);
                let mut request = String::new();
                let _ = reader.read_line(&mut request);
                let path = request.split_whitespace().nth(1).unwrap_or("").to_owned();
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                let response = match files.iter().find(|(file, _)| *file == path) {
                    Some((_, body)) => format!(
                        "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\n\
                         Content-Type: text/plain; charset=utf-8\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    ),
                    None => "HTTP/1.1 404 Not Found\r\nAccess-Control-Allow-Origin: *\r\n\
                             Content-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_owned(),
                };
                let mut stream = stream;
                let _ = stream.write_all(response.as_bytes());
            }
        });
        Ok(base)
    }

    /// A `/seed/<url>` link creates a space from the definitions at <url>,
    /// served by another site, and only once the person confirms.
    ///
    /// The seed declares a `/seeded` route whose view template is a file it
    /// `!include`s from beside it, so the page rendering in the new space is
    /// the proof that every hop happened: the link reached the seed page,
    /// its dialog submitted the URL as the seed, the worker fetched it
    /// cross-origin and inlined its include, and the space it created
    /// carries the result. First, a seed that does not exist must say so in
    /// the dialog and create nothing.
    #[dialog_common::test]
    async fn it_creates_a_space_from_a_seed_link(env: TestEnvironment) -> Result<()> {
        let seed = concat!(
            "route!: &route/seeded\n",
            "  this: id:tonk:e2e/route/seeded\n",
            "  path: \"/seeded\"\n",
            "  concept: tonk:e2e/seeded\n",
            "\n",
            "concept!: &e2e/seeded\n",
            "  this: tonk:e2e/seeded\n",
            "  description: A page defined by a seed.\n",
            "  with:\n",
            "    path:\n",
            "      description: The active path, picked off the site.\n",
            "      the: xyz.tonk.site/path\n",
            "      cardinality: :one\n",
            "      as: text\n",
            "\n",
            "view!:\n",
            "  this: tonk:e2e/seeded\n",
            "  show:\n",
            "    ui: !include/text ./seeded.html\n",
        );
        let base = serve_cross_origin(vec![
            ("/lib/seed.yaml", seed.to_owned()),
            (
                "/lib/seeded.html",
                "<p class=\"seeded-mark\">seeded from another site</p>\n".to_owned(),
            ),
        ])?;

        let driver = driver_with_prf(&env).await?;
        driver.goto(env.tonk_web.as_str()).await?;
        let before = space_keys(&driver).await?;

        // A seed that is not there: the dialog says so, nothing is created.
        let missing = format!("{base}/lib/missing.yaml");
        driver
            .goto(env.tonk_web.join(&format!("seed/{missing}"))?.as_str())
            .await?;
        enter_guest(&driver).await?;
        // The dialog opens itself on arrival; its field is usable once shown.
        wait_for_displayed(&driver, "space-create[autoopen] input[name=name]")
            .await?
            .send_keys("Not seeded")
            .await?;
        click(&driver, "space-create[autoopen] [data-space-create-submit]").await?;
        wait_for_text_containing(
            &driver,
            "space-create[autoopen] [data-space-create-error]",
            "Couldn't use those definitions",
        )
        .await?;
        let refusal = element(&driver, "space-create[autoopen] [data-space-create-error]")
            .await?
            .text()
            .await?;
        assert!(refusal.contains("404"), "the refusal says why: {refusal}");
        driver.enter_default_frame().await?;
        assert_eq!(
            space_keys(&driver).await?,
            before,
            "a seed that cannot be used must not create a space"
        );

        // The real seed: the page names where it comes from, and asks.
        let source = format!("{base}/lib/seed.yaml");
        driver
            .goto(env.tonk_web.join(&format!("seed/{source}"))?.as_str())
            .await?;
        enter_guest(&driver).await?;
        let name = wait_for_displayed(&driver, "space-create[autoopen] input[name=name]").await?;
        wait_for_text_containing(
            &driver,
            "space-create[autoopen] .space-create-help",
            &source,
        )
        .await?;
        let carried = element(&driver, "space-create[autoopen] input[name=seed]")
            .await?
            .prop("value")
            .await?;
        assert_eq!(
            carried.as_deref(),
            Some(source.as_str()),
            "the dialog must submit the URL it shows"
        );
        name.send_keys("Seeded from a link").await?;
        click(&driver, "space-create[autoopen] [data-space-create-submit]").await?;
        driver.enter_default_frame().await?;
        await_url_containing(&driver, "/space/").await?;
        let key = await_new_space(&driver, &before).await?;

        // The seed's own page, in the new space, rendered from the file it
        // included.
        driver
            .goto(env.tonk_web.join(&format!("space/{key}/seeded"))?.as_str())
            .await?;
        enter_space_view(&driver).await?;
        let mark = wait_for_displayed(&driver, ".seeded-mark").await?;
        assert_eq!(mark.text().await?, "seeded from another site");

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_creates_a_local_only_space_from_the_hub_wizard(env: TestEnvironment) -> Result<()> {
        // The authenticator id comes along so the ceremony can be
        // observed: a passkey either got minted or it did not.
        let (driver, authenticator) = driver_with_prf_authenticator(&env).await?;
        driver.goto(env.tonk_web.as_str()).await?;

        // Nothing is registered: a device has an account from first
        // boot, but no provider serves it until someone signs up.
        let customer = get_json(&driver, "/api/customer").await?;
        assert!(
            customer["body"]["provider"].as_str().is_none(),
            "this profile must not be served yet: {customer}",
        );

        let before = space_keys(&driver).await?;
        submit_hub_wizard_with(&driver, "Offline notes").await?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let key = loop {
            let now = space_keys(&driver).await?;
            if let Some(key) = now.iter().find(|key| !before.contains(key)) {
                break key.clone();
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the wizard never created a space; before={before:?} now={now:?}",
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        await_url_containing(&driver, &format!("/space/{key}")).await?;

        // Give the handler's post-navigation attach step room to run, so
        // "no remote" means it declined rather than that we looked early.
        tokio::time::sleep(Duration::from_secs(3)).await;
        let info = get_json(&driver, &format!("/api/repository/{key}")).await?;
        let info = successful_body("read the space configuration", &info);
        assert!(
            info["remote"]
                .as_object()
                .is_none_or(serde_json::Map::is_empty),
            "a space created before registering must wire no remote, got {}",
            info["remote"],
        );
        assert!(
            info["branch"]["main"]["upstream"].is_null(),
            "main must track nothing, got {}",
            info["branch"]["main"]["upstream"],
        );

        // The space is local-only, which is what makes sharing it
        // refuse. Walk the rest of the flow from that refusal, asserting
        // at each step on WHAT THE USER SEES rather than on the fact
        // behind it.
        //
        // That distinction is the whole point of these steps. The
        // command is already covered by
        // `it_answers_whether_an_address_is_registered`, which polls the
        // worker's row directly — and therefore passes whether or not
        // anything ever renders the answer. The dialog shipped with a
        // write and no read, latching on "Checking…" forever, and that
        // test stayed green throughout.
        // The bar offers an account gate: nothing is registered.
        // That is the visible half of the account
        // subscription — when its query failed, no frame ever arrived
        // and the bar kept requiring an account even after someone registered.
        await_share_action(&driver, "account").await?;
        open_register_dialog(&driver).await?;

        // The contained FABB task starts with a disabled Continue action.
        // It must not become actionable until the lookup replaces it with
        // the account-specific step; starting a ceremony before that can
        // create an orphan passkey for an address that already has one.
        let idle = register_action_label(&driver).await?;
        assert_eq!(idle, "");
        let disabled = driver
            .execute(
                r#"return document.querySelector('#tonk-register-action')?.disabled ?? null;"#,
                Vec::new(),
            )
            .await?;
        assert_eq!(
            disabled.json(),
            &serde_json::Value::Bool(true),
            "the initial Continue action must stay disabled until the lookup answers",
        );

        type_into_register_dialog(&driver, "nobody@example.com").await?;
        let label = await_register_action(&driver, "make account").await?;
        assert_eq!(
            label, "make account",
            "an address nobody registered is the create branch",
        );

        // The lookup itself must NOT have run a ceremony. `check-email`
        // and `account/register` are the same shape, and before the
        // marker every keystroke's lookup also decoded as a
        // registration — so a passkey prompt appeared while the user was
        // still typing.
        let typed = credential_count(&driver, &authenticator).await?;
        assert_eq!(
            typed, 0,
            "typing an address must not mint a passkey, got {typed}",
        );

        // Clicking it must actually RUN a ceremony. A successful
        // transact only means the command was accepted; the worker then
        // asks the page to run WebAuthn. When nothing on the page
        // listened for that request the dialog still reported success,
        // so the credential count is what tells the difference.
        click_register_action(&driver).await?;
        type_into_settled_row(&driver, "display name", "Nobody").await?;
        let after = await_credential_count(&driver, &authenticator, 1).await?;
        assert_eq!(after, 1, "the ceremony mints a passkey");

        // The share cannot finish until the address is confirmed: the
        // access service refuses to provision a customer that still
        // awaits activation ("the subject's own registration awaits
        // email activation"), so minting before this is asking for a
        // refusal, not for a link. In a second tab, because the cluster
        // is a DOM element with no persistence and this tab is holding
        // the ceremony that the share is waiting on.
        activate_in_another_tab(&driver, &env, "nobody@example.com").await?;

        // Confirmation comes home to the waiting cluster as a fact, and
        // the ceremony walks the rest of its steps: the address settles
        // as verified, the name commits, and the closing action is the
        // thing the share was for.
        await_row_value(&driver, "email", "verified").await?;
        assert_eq!(await_settled_row(&driver, "display name").await?, "Nobody");
        await_register_action(&driver, "copy share link").await?;
        click_register_action(&driver).await?;

        // ...and THEN the share it interrupted finishes, which is the
        // feature: the space gains the remote it refused to share
        // without, and the invite link arrives.
        await_share_link(&driver, &key).await?;

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_keeps_agent_invitation_out_of_the_blank_canvas(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        driver.goto(env.tonk_web.as_str()).await?;
        let before = space_keys(&driver).await?;
        submit_hub_wizard(&driver).await?;
        let key = await_new_space(&driver, &before).await?;
        await_url_containing(&driver, &format!("/space/{key}")).await?;
        enter_space_view(&driver).await?;
        wait_for_displayed(&driver, ".blank-canvas").await?;
        let canvas = driver
            .execute(
                r#"return {
                    inviteMounts: document.querySelectorAll('.blank-canvas page-mount').length,
                    deeplinks: document.querySelectorAll('.blank-canvas__deeplink').length,
                    handoffStatuses: document.querySelectorAll('[data-agent-handoff-status]').length
                };"#,
                Vec::new(),
            )
            .await?;
        assert!(
            canvas.json()["inviteMounts"] == 0
                && canvas.json()["deeplinks"] == 0
                && canvas.json()["handoffStatuses"] == 0,
            "the blank canvas must not start an agent invitation: {}",
            canvas.json()
        );
        driver.enter_default_frame().await?;
        await_share_action(&driver, "account").await?;
        enter_guest(&driver).await?;
        let gate = driver
            .execute(
                r#"const root = document.querySelector('tonk-fab')?.shadowRoot;
                   root?.querySelector('.space')?.click();
                   root?.querySelector('.agent')?.click();
                   return {
                     hidden: root?.querySelector('#agent-panel')?.hasAttribute('hidden'),
                     prompt: root?.querySelector('.agent-continue span')?.textContent?.trim()
                   };"#,
                Vec::new(),
            )
            .await?;
        assert!(
            gate.json()["hidden"] == false
                && gate.json()["prompt"] == "add an account to connect an agent",
            "the FABB must offer the account gate for agent invitations: {}",
            gate.json()
        );

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_pins_and_sorts_spaces_in_the_hub(env: TestEnvironment) -> Result<()> {
        let driver = env.driver().await?;
        let zebra = create_space(&driver, "Zebra").await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        create_space(&driver, "Atlas").await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        let first = "hub-collection > .space-card:first-of-type .hub-name";
        wait_for_text(&driver, first, "Atlas").await?;
        let card = format!(".space-card[data-space-subject$='{zebra}']");
        click(&driver, &format!("{card} .hub-toggle")).await?;
        click(&driver, &format!("{card} [data-space-pin]")).await?;
        wait_for_text(&driver, &format!("{card}[data-pinned] .hub-name"), "Zebra")
            .await
            .context("pin click did not reflect in the Zebra card")?;
        wait_for_text(&driver, first, "Zebra")
            .await
            .context("pinned Zebra did not move to the top")?;
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        wait_for_text(&driver, first, "Zebra")
            .await
            .context("pin order did not survive reloading the hub")?;
        click(&driver, &format!("{card} .hub-toggle")).await?;
        wait_for_text(&driver, &format!("{card} [data-space-pin]"), "unpin space").await?;
        click(&driver, &format!("{card} [data-space-pin]")).await?;
        wait_for_text(&driver, first, "Atlas").await?;

        // Open directly so visit tracking cannot rely on clicking a hub row.
        let visit_started = driver
            .execute("return Date.now();", Vec::new())
            .await?
            .json()
            .as_u64()
            .context("browser did not return a visit timestamp")?;
        goto(
            &driver,
            env.tonk_web.join(&format!("space/{zebra}"))?.as_str(),
        )
        .await?;
        enter_space_view(&driver).await?;
        // Frame attachment can precede the visit transaction. Stay on the
        // direct route until its new timestamp is observable on profile main.
        driver.enter_default_frame().await?;
        let subject = if zebra.starts_with("did:") {
            zebra.clone()
        } else {
            format!("did:key:{zebra}")
        };
        let visit = await_subscription(
            &driver,
            "/api/repository/profile:tonk/branch/main/query",
            serde_json::json!({
                "predicate": {"with": {
                    "opened": {"the": "xyz.tonk.hub/opened", "as": "Float", "cardinality": "one"}
                }},
                "terms": {"this": subject, "opened": {"?": {"name": "opened"}}}
            }),
            &format!(
                "return (frame.conclusions || frame.asserted || []).some(row => row.fields?.opened >= {visit_started});"
            ),
            30_000,
        )
        .await;
        if let Err(error) = visit {
            let diagnostics = match enter_guest(&driver).await {
                Ok(()) => driver
                    .execute(
                        r#"const marker = document.querySelector('hub-preferences[data-visit]');
                           const sibling = marker?.nextElementSibling;
                           const display = document.querySelector("tonk-display[model='tonk:repository'][view='title']");
                           return {
                             marker: Boolean(marker),
                             upgraded: typeof marker?.save === 'function',
                             siblingTag: sibling?.localName,
                             siblingState: sibling?.dataset.state,
                             titleState: display?.dataset.state,
                             entityMatches: Boolean(marker?.dataset.visit && display?.getAttribute('entity') === marker.dataset.visit),
                             attempted: Boolean(marker?.dataset.visit && window.__tonkVisitedSpace === marker.dataset.visit),
                           };"#,
                        Vec::new(),
                    )
                    .await
                    .map(|result| result.json().to_string())
                    .unwrap_or_else(|_| "unavailable".into()),
                Err(_) => "guest frame unavailable".into(),
            };
            return Err(error.context(format!(
                "waiting for a new Zebra direct visit on profile main; guest: {diagnostics}"
            )));
        }
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        let sort = wait_for_displayed(&driver, "[data-space-sort]").await?;
        thirtyfour::components::SelectElement::new(&sort)
            .await?
            .select_by_value("recent")
            .await
            .context("select recently opened in the hub")?;
        wait_for_displayed(&driver, "[data-space-sort]:enabled").await?;
        wait_for_text(&driver, first, "Zebra")
            .await
            .context("direct visit did not make Zebra the most recently opened space")?;
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        wait_for_text(&driver, first, "Zebra")
            .await
            .context("recent sort did not survive reloading the hub")?;
        wait_for_text(&driver, &format!("{card} [data-space-opened]"), "just now").await?;
        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_renames_a_space_from_the_hub(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        driver.goto(env.tonk_web.as_str()).await?;
        let before = space_keys(&driver).await?;
        submit_hub_wizard_with(&driver, "Before rename").await?;
        let key = await_new_space(&driver, &before).await?;

        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        hub_style_applied(&driver).await?;
        driver.set_window_rect(0, 0, 390, 480).await?;
        let card = format!(".space-card[data-space-subject='{key}']");
        wait_for_displayed(&driver, &format!("{card} .hub-toggle")).await?;
        driver
            .execute(
                "document.querySelector(arguments[0]).scrollIntoView({block: 'center'});",
                vec![serde_json::json!(format!("{card} .hub-toggle"))],
            )
            .await?;
        click(&driver, &format!("{card} .hub-toggle")).await?;
        wait_for_displayed(&driver, &format!("{card} .hub-own")).await?;
        click(&driver, &format!("{card} [data-space-rename-open]")).await?;
        wait_for_displayed(&driver, &format!("{card} [data-space-rename-dialog]")).await?;

        let input = element(&driver, &format!("{card} [data-space-rename-input]")).await?;
        let select_all = if cfg!(target_os = "macos") {
            Key::Command + "a"
        } else {
            Key::Control + "a"
        };
        input.send_keys(select_all).await?;
        input.send_keys("After rename").await?;
        click(&driver, &format!("{card} [data-space-rename-submit]")).await?;
        wait_for_text(&driver, &format!("{card} .hub-name"), "After rename").await?;

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_cancels_and_confirms_removal_in_the_expanded_row(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        driver.goto(env.tonk_web.as_str()).await?;
        let before = space_keys(&driver).await?;
        submit_hub_wizard(&driver).await?;
        let key = await_new_space(&driver, &before).await?;

        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        let remove = format!("space-remove[data-space-subject='{key}']");
        let opener_selector = format!("{remove} [data-space-remove-open]");
        let dialog_selector = format!("{remove} hub-row-task[data-space-remove-dialog]");
        let submit_selector = format!("{dialog_selector} [data-space-remove-submit]");
        hub_style_applied(&driver).await?;
        click(&driver, &format!(".hub-row:has({remove}) .hub-toggle")).await?;
        click(&driver, &opener_selector).await?;
        wait_for_displayed(&driver, &dialog_selector).await?;

        let safe_focus = driver
            .execute(
                "return document.activeElement?.matches('[data-row-cancel]');",
                Vec::new(),
            )
            .await?;
        assert_eq!(safe_focus.json(), true, "the safe answer starts focused");

        driver
            .action_chain()
            .send_keys(Key::Escape)
            .perform()
            .await?;
        let restored = driver
            .execute(
                r#"return {
                     open: !document.querySelector(arguments[0])?.hidden,
                     opener: document.activeElement?.matches('[data-space-remove-open]') || false
                   };"#,
                vec![serde_json::json!(dialog_selector)],
            )
            .await?;
        assert_eq!(restored.json()["open"], false);
        assert_eq!(
            restored.json()["opener"],
            true,
            "Escape must restore the remove opener"
        );

        click(&driver, &opener_selector).await?;
        wait_for_displayed(&driver, &dialog_selector).await?;
        let association = driver
            .execute(
                r#"const button = document.querySelector(arguments[0]).querySelector('[data-space-remove-submit]');
                   const form = document.querySelector(arguments[0]).querySelector('form[data-remove]');
                   return {
                     attribute: button?.getAttribute('form') || null,
                     associated: button?.form?.id || null,
                     expected: form?.id || null
                   };"#,
                vec![serde_json::json!(dialog_selector)],
            )
            .await?;
        let expected_form = association.json()["expected"]
            .as_str()
            .ok_or_else(|| anyhow!("the rendered remove form has no id: {}", association.json()))?;
        assert_eq!(
            association.json()["associated"].as_str(),
            Some(expected_form),
            "the rendered remove button must submit its row's form: {}",
            association.json()
        );
        click(&driver, &submit_selector).await?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let spaces = space_keys(&driver).await?;
            if !spaces.contains(&key) {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!(
                    "removed space {key:?} remained in the profile listing: {spaces:?}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        wait_for_absent(&driver, &remove).await?;
        let mut remaining = space_keys(&driver).await?;
        let mut expected = before;
        remaining.sort();
        expected.sort();
        assert_eq!(remaining, expected, "removal preserves the other spaces");

        driver.quit().await?;
        Ok(())
    }

    /// Sign up in order to share, end to end, as a person does it.
    ///
    /// Every other test here reaches into the worker: it builds a claim
    /// in Rust, or polls a row, or asserts on `/api/repository`. Each of
    /// those passes while the thing the user touches is broken — which
    /// is how the registration dialog shipped latched on "Checking…"
    /// forever with a green suite.
    ///
    /// This one only clicks and reads. It is deliberately the longest
    /// test in the file, because the value is in the SEQUENCE: steps
    /// that pass alone still fail in order.
    ///
    #[dialog_common::test]
    async fn it_signs_up_to_share_and_hands_over_the_link(env: TestEnvironment) -> Result<()> {
        let (driver, authenticator) = driver_with_prf_authenticator(&env).await?;

        // 1–2. The Hub starts without spaces.
        driver.goto(env.tonk_web.as_str()).await?;
        let spaces = space_keys(&driver).await?;
        assert!(
            spaces.is_empty(),
            "a fresh profile has no spaces, got {spaces:?}"
        );

        // 3–4. Create one, and land in it.
        submit_hub_wizard(&driver).await?;
        let key = await_new_space(&driver, &spaces).await?;
        await_url_containing(&driver, &format!("/space/{key}")).await?;

        // 5–6. Share offers to log in: nothing is registered.
        open_space_actions(&driver).await?;
        await_share_action(&driver, "account").await?;

        // 7–8. The cluster comes up with the address field focused, so
        // typing works without aiming at anything.
        click_share_action(&driver, "account").await?;
        await_register_dialog(&driver).await?;
        assert_eq!(
            focused_element_id(&driver).await?,
            "tonk-register-email",
            "the address field must take focus when the cluster opens",
        );

        // 9–10. An address nobody has reveals the create step. The label
        // IS the routing decision, so asserting it covers the whole loop:
        // command dispatched, answer written, subscription delivered.
        let email = "alice@web.mail";
        type_into_register_dialog(&driver, email).await?;
        await_register_action(&driver, "make account").await?;

        // 11–12. Running it waits on the platform, and says so.
        let before = credential_count(&driver, &authenticator).await?;
        click_register_action(&driver).await?;
        type_into_settled_row(&driver, "display name", "Alice").await?;
        await_register_action(&driver, "waiting for device").await?;

        // 12–13. The ceremony settles into a record naming the device.
        await_credential_count(&driver, &authenticator, before + 1).await?;
        let passkey = await_settled_row(&driver, "passkey").await?;
        assert!(
            passkey.contains(" on "),
            "the passkey row names the device, got {passkey:?}",
        );

        // 14. And the narrator asks for the emailed link.
        await_narrator_containing(&driver, "confirmation link").await?;

        // 15–17. Open it, accept, and come back — in the tab the
        // emailed link opens, which is also the only place the cluster
        // survives it.
        activate_in_another_tab(&driver, &env, email).await?;

        // 18. The email row settles: the address is confirmed.
        //
        // Waiting for the VALUE, not merely for a settled row: the row
        // is already settled at `awaiting confirmation` while the link
        // is out, so asking only "has it settled" answers yes before
        // activation has reached this tab at all.
        let staged: Result<()> = async {
            await_row_value(&driver, "email", "verified").await?;

            // 19. Then the name, typed and committed.
            assert_eq!(await_settled_row(&driver, "display name").await?, "Alice");

            // 20–22. The closing action is the thing the share was for.
            await_register_action(&driver, "copy share link").await?;
            watch_clipboard(&driver).await?;
            click_register_action(&driver).await?;
            await_register_action(&driver, "copying link…").await?;
            await_narrator_containing(&driver, "invite someone into a space").await?;
            Ok(())
        }
        .await;
        if let Err(error) = staged {
            dump_browser_log(&driver, &env).await;
            return Err(error);
        }

        // 23. And it really is an invite.
        //
        // The narrator IS the observation. The link itself is
        // overlay-only by design — it carries the membership seed in its
        // fragment, so `Credential` and `InviteState` are asserted into
        // the session overlay and never written to a branch — which
        // means no query from here can read it, and the clipboard needs
        // a permission the harness's Chrome does not grant. What the
        // page says once it holds a link is the reachable proof that it
        // does, and the dialog only says it in that one branch.
        await_narrator_containing(&driver, "invite someone into a space").await?;

        // 24–25. A fresh profile opening it lands in the same space.
        //
        // The link comes from the clipboard, read in the page that just
        // wrote it: the copy is a user gesture, which is what grants the
        // permission, and the row behind it is overlay-only so no query
        // from out here can reach it.
        // An open invite is a ticket link: the space's own address, with
        // the seed of the key its ticket is kept for as the fragment.
        let invite = copied_text(&driver).await?;
        let (address, seed) = invite
            .split_once('#')
            .ok_or_else(|| anyhow!("an invite carries its seed in a fragment, got {invite:?}"))?;
        assert!(
            address.contains(&format!("/space/{key}")) && !seed.is_empty(),
            "the copied link must be a ticket link into the space, got {invite:?}",
        );
        let guest = driver_with_prf(&env).await?;
        guest.goto(&invite).await?;
        await_url_containing(&guest, &key).await?;

        guest.quit().await?;
        driver.quit().await?;
        Ok(())
    }

    /// The Hub offers to add an account, and does it in one step.
    ///
    /// It used to read "log in" and navigate to `/settings`, which put
    /// two surfaces between the label and the ceremony — press it, land
    /// on a panel, press "add an account" there, meet the cluster only
    /// then. It also named the wrong act: the address decides whether it
    /// creates a passkey or signs you in, so half of "log in"'s readers
    /// were told something untrue before they had typed anything.
    ///
    /// Both halves are asserted from the page, because both are what a
    /// person sees: the word on the control, and what one press does.
    #[dialog_common::test]
    async fn it_adds_an_account_from_the_hub_in_one_step(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        driver.goto(env.tonk_web.as_str()).await?;

        // The word on the control, before anything is linked — a plain
        // action, so it must not dress up as a dropdown: no caret ever
        // (the cell is a tab of the hub bar), no menu-button ARIA.
        enter_hub(&driver).await?;
        wait_for_text_containing(&driver, "[data-account-trigger]", "add an account").await?;
        let affordance = driver
            .execute(
                r##"
                const trigger = document.querySelector("[data-account-trigger]");
                return {
                    haspopup: trigger ? trigger.getAttribute("aria-haspopup") : "no trigger",
                    caret: !!(trigger && trigger.querySelector(".g")),
                    accountHeight: trigger.getBoundingClientRect().height,
                    inTop: !!trigger.closest('.hub-top'),
                };
                "##,
                Vec::new(),
            )
            .await?;
        assert_eq!(
            affordance.json()["haspopup"],
            serde_json::Value::Null,
            "the add-an-account trigger is not a menu button",
        );
        assert_eq!(
            affordance.json()["caret"],
            false,
            "the account cell draws no dropdown caret",
        );

        // Your name stands at the top of the page, a 44px target.
        assert_eq!(affordance.json()["accountHeight"], 44.0);
        assert_eq!(affordance.json()["inTop"], true);

        // One press. The cell is the account tab: it pushes `/account`
        // into the same document, and the page the Hub asks for is the
        // TOP page's cluster — so the press must not reload anything.
        // The top document's own clock: the hub frame has one of its own.
        driver.enter_default_frame().await?;
        let before = driver
            .execute("return performance.timeOrigin", Vec::new())
            .await?
            .json()
            .clone();
        enter_hub(&driver).await?;
        click(&driver, "[data-account-trigger]").await?;
        await_register_dialog(&driver).await?;

        driver.enter_default_frame().await?;
        let presentation = driver
            .execute(
                r#"const dialog = document.querySelector('#tonk-register');
                   const panel = dialog.querySelector('.fabb-task').getBoundingClientRect();
                   return {
                     radius: getComputedStyle(dialog.querySelector('.fabb-task')).borderTopLeftRadius,
                     width: panel.width,
                     modal: dialog.matches(':modal'),
                     anchored: dialog.hasAttribute('data-anchored'),
                     heading: getComputedStyle(dialog.querySelector('#tonk-register-head')).display,
                     cancel: getComputedStyle(dialog.querySelector('#tonk-register-dismiss')).display,
                     action: dialog.querySelector('#tonk-register-action').textContent,
                     disabled: dialog.querySelector('#tonk-register-action').disabled,
                     right: innerWidth - panel.right,
                     top: panel.top,
                     height: panel.height,
                     bottom: innerHeight - panel.bottom,
                   };"#,
                Vec::new(),
            )
            .await?;
        let presentation = presentation.json();
        assert_eq!(presentation["modal"], true, "{presentation}");
        assert_eq!(presentation["anchored"], true, "{presentation}");
        assert_eq!(presentation["radius"], "12px", "{presentation}");
        assert_eq!(presentation["width"], 480, "{presentation}");
        assert_ne!(presentation["heading"], "none", "{presentation}");
        assert_ne!(presentation["cancel"], "none", "{presentation}");
        assert_eq!(presentation["action"], "", "{presentation}");
        assert_eq!(presentation["disabled"], true, "{presentation}");
        assert!(
            presentation["right"].as_f64().unwrap_or(-1.0) >= 8.0,
            "{presentation}"
        );
        assert!(
            presentation["top"].as_f64().unwrap_or(f64::INFINITY) < 200.0,
            "the account form should open below its header action: {presentation}"
        );
        assert!(
            presentation["height"].as_f64().unwrap_or(f64::INFINITY) < 550.0,
            "the email step should be a compact form: {presentation}"
        );
        assert!(
            presentation["bottom"].as_f64().unwrap_or(-1.0) >= 8.0,
            "{presentation}"
        );
        let landed = driver.current_url().await?;
        assert_eq!(
            landed.path(),
            "/account",
            "the account cell is the account page, got {landed}",
        );
        assert_eq!(
            driver
                .execute("return performance.timeOrigin", Vec::new())
                .await?
                .json(),
            &before,
            "adding an account happens in place, with no reload in between",
        );

        // Finish the ceremony the cluster raised. The Hub is never
        // reloaded from here on, so what the trigger shows next can only
        // come from its live account-name subscription.
        type_into_register_dialog(&driver, "hub-one-step@example.com").await?;
        await_register_action(&driver, "make account").await?;
        click_register_action(&driver).await?;
        type_into_settled_row(&driver, "display name", "Hub Owner").await?;
        await_settled_row(&driver, "passkey").await?;
        await_narrator_containing(&driver, "confirmation link").await?;

        enter_hub(&driver).await?;
        let background = driver
            .execute(
                r#"return {
                    settingsVisible: !!document.querySelector('[data-settings-view]')?.getClientRects().length,
                    spacesVisible: !!document.querySelector('hub-collection[data-spaces-view]')?.getClientRects().length,
                    noticeVisible: !!document.querySelector('.account-email-notice')?.getClientRects().length,
                };"#,
                Vec::new(),
            )
            .await?;
        assert_eq!(
            background.json()["settingsVisible"],
            false,
            "{background:?}"
        );
        assert_eq!(background.json()["spacesVisible"], true, "{background:?}");
        assert_eq!(background.json()["noticeVisible"], false, "{background:?}");

        // The label flips from the offer to the member's name without a
        // reload, and the cell stays the account tab: no menu grows on it.
        enter_hub(&driver).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let state = driver
                .execute(
                    r##"
                    const trigger = document.querySelector("[data-account-trigger]");
                    const label = trigger && trigger.querySelector("[data-account-label]");
                    return {
                        label: label ? label.textContent : "",
                        haspopup: trigger ? trigger.getAttribute("aria-haspopup") : null,
                    };
                    "##,
                    Vec::new(),
                )
                .await?;
            let label = state.json()["label"].as_str().unwrap_or("").to_owned();
            if !label.is_empty() && label != "add an account" {
                assert_eq!(
                    state.json()["haspopup"].as_str(),
                    None,
                    "a linked trigger is still the account tab, not a menu button",
                );
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the trigger still reads {label:?}: the account-name subscription \
                 never delivered the linked name",
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        driver.enter_default_frame().await?;
        driver.goto(env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        wait_for_displayed(&driver, "[data-account-trigger] [data-account-name]").await?;
        click(&driver, "[data-account-trigger]").await?;
        await_url_path(&driver, "/settings").await?;
        enter_hub(&driver).await?;
        wait_for_displayed(&driver, "[data-account-sheet] [data-settings-name]").await?;
        wait_for_displayed(&driver, "[data-settings-passkey-created]").await?;
        wait_for_displayed(&driver, "[data-sign-out-open]").await?;
        #[cfg(feature = "connection-invites")]
        wait_for_displayed(&driver, "[data-agent-connections]").await?;
        let settings = driver
            .execute(
                r#"const sheet = document.querySelector('[data-account-sheet]').getBoundingClientRect();
                   const spaces = document.querySelector('[data-spaces-sheet]')?.getBoundingClientRect();
                   const sections = [...document.querySelectorAll('[data-account-sheet] .hub-sec')]
                     .filter((node) => node.getBoundingClientRect().height > 0)
                     .map((node) => node.getBoundingClientRect());
                   return {
                     line: document.querySelector('[data-account-line]')?.textContent,
                     close: !!document.querySelector('[data-account-sheet] .hub-line [data-account-close]'),
                     saveButton: !!document.querySelector('[data-profile-rename-submit]'),
                     spacesBelow: !!spaces && spaces.height > 0 && spaces.top >= sheet.bottom,
                     oneColumn: sections.every((box) => Math.abs(box.left - sections[0].left) <= 1),
                     inOrder: sections.every((box, i) => i === 0 || box.top >= sections[i - 1].bottom - 1),
                     agentAccess: !!document.querySelector('[data-agent-connections]'),
                     agentAccessVisible: !document.querySelector('[data-agent-connections]')?.hidden,
                     pageBottom: document.querySelector('.hub-page').getBoundingClientRect().bottom,
                     contentBottom: document.querySelector('.hub-page > main').getBoundingClientRect().bottom,
                     switchPanel: !!document.querySelector('.switch-panel'),
                     passkeyDate: document.querySelector('[data-settings-passkey-created]')?.textContent,
                   };"#,
                Vec::new(),
            )
            .await?;
        let settings = settings.json();
        assert_eq!(settings["line"], "account settings", "{settings}");
        assert_eq!(settings["close"], true, "{settings}");
        assert_eq!(
            settings["saveButton"], false,
            "the name saves on leave: {settings}"
        );
        assert_eq!(
            settings["spacesBelow"], true,
            "the account sheet opens above your spaces: {settings}"
        );
        assert_eq!(settings["oneColumn"], true, "{settings}");
        assert_eq!(settings["inOrder"], true, "{settings}");
        assert_eq!(settings["switchPanel"], false, "{settings}");
        assert_eq!(settings["agentAccess"], true, "{settings}");
        assert_eq!(
            settings["agentAccessVisible"],
            cfg!(feature = "connection-invites"),
            "{settings}"
        );
        assert!(
            settings["pageBottom"].as_f64().unwrap()
                >= settings["contentBottom"].as_f64().unwrap() + 64.0,
            "the page's foot escaped the page background: {settings}"
        );
        assert!(
            settings["passkeyDate"]
                .as_str()
                .is_some_and(|date| date.chars().any(char::is_alphabetic)),
            "passkey creation date should be readable rather than raw seconds: {settings}"
        );

        #[cfg(feature = "connection-invites")]
        {
            driver.enter_default_frame().await?;
            driver.set_window_rect(0, 0, 1200, 1200).await?;
            capture_handoff_page(&driver, "account-grid").await?;
        }

        driver.quit().await?;
        Ok(())
    }

    /// The account subscription's query actually returns rows.
    ///
    /// It shipped without binding `this`, which is a query ERROR rather
    /// than a wildcard: every attempt failed with `UnboundVariable` and
    /// no frame ever arrived. Nothing said so — the bar simply fell back
    /// to its defaults and reported stale sync, kept offering "log in to
    /// share" to an active account, and pushed toward creating a second
    /// one. Three symptoms, one missing term, no error anywhere.
    #[dialog_common::test]
    async fn it_reads_the_account_state_the_bar_subscribes_to(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, "subscribed@example.com").await?;

        let rows = post_json(
            &driver,
            "/api/repository/profile:tonk/branch/main/query",
            // The bar's query, inlined: `tonk-ui` does not depend on
            // `tonk-fab`. Pinned to it by
            // `logic::account_state_query::it_binds_its_subject`, which
            // asserts the same shape from the other side.
            serde_json::json!({
                "predicate": { "with": {
                    "activated_at": {
                        "the": "xyz.tonk.account/activated-at",
                        "as": "natural:64", "cardinality": "one"
                    }
                } },
                "terms": {
                    "this": { "?": { "name": "account" } },
                    "activated_at": { "?": { "name": "activated_at" } },
                }
            }),
        )
        .await?;
        let rows = successful_body("read the account state", &rows);
        let rows = rows.as_array().context("the query answers with rows")?;
        assert!(
            !rows.is_empty(),
            "an activated account must resolve, got {rows:?}",
        );
        // Presence, not a status string: the row resolves only when the
        // account has an activation fact, so a row arriving at all is the
        // answer. The bar reads it the same way.
        assert!(
            rows[0]["fields"]["activated_at"].as_u64().is_some(),
            "and carry when it activated: {rows:?}",
        );
        // Where the account syncs is on the REGISTRATION, not here: it is
        // known at enrollment and unchanged by activation, which is what
        // lets a client attach its remote before the emailed link is
        // opened and learn it was activated from the gate answering 200.

        driver.quit().await?;
        Ok(())
    }

    /// The bar stops offering to log in once an account exists.
    ///
    /// The rendered half of the same subscription. Asserting on the action
    /// the user sees rather than on the fact behind it is what catches a
    /// query that silently answers nothing: the fact was right the whole
    /// time the bar was wrong.
    #[dialog_common::test]
    async fn it_offers_the_copy_action_once_an_account_exists(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        driver.goto(env.tonk_web.as_str()).await?;

        // `create_space` answers with the full DID; prefixing `did:key:`
        // again names nothing, and the bar then has no space to answer
        // about.
        let key = create_space(&driver, "Shareable").await?;
        driver
            .goto(env.tonk_web.join(&format!("space/{key}"))?.as_str())
            .await?;
        await_share_action(&driver, "account").await?;

        sign_up(&driver, &env, "bar-flips@example.com").await?;
        driver
            .goto(env.tonk_web.join(&format!("space/{key}"))?.as_str())
            .await?;

        await_share_action(&driver, "link").await?;

        driver.quit().await?;
        Ok(())
    }

    /// Activating rewrites the answer about the address.
    ///
    /// `EmailStatus` was written only by the lookup handler, so an
    /// address checked BEFORE registering stayed `unregistered` in the
    /// overlay forever — and the form kept offering to create an account
    /// for one that had just finished activating. The order here is the
    /// point: check first, register second.
    #[dialog_common::test]
    async fn it_refreshes_the_address_answer_when_the_account_activates(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        driver.goto(env.tonk_web.as_str()).await?;
        wait_for_service_worker(&driver).await?;

        // Ask about the address while nobody has it.
        let taken = "activates@example.com";
        let dispatched = post_json(
            &driver,
            "/api/repository/profile:tonk/branch/main/transact",
            check_email_claim_json(taken),
        )
        .await?;
        successful_body("dispatch account/check-email", &dispatched);
        assert_eq!(
            await_email_status(&driver, taken).await?,
            "unregistered",
            "nobody has it yet",
        );

        // Now register and activate it.
        sign_up(&driver, &env, taken).await?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            // Ask again, the way the form does every time the address is
            // typed. The answer is written when the question is asked;
            // nothing re-publishes it behind the scenes, so an answer
            // from before the account existed stays exactly as true as
            // it was when it was given.
            let asked = post_json(
                &driver,
                "/api/repository/profile:tonk/branch/main/transact",
                check_email_claim_json(taken),
            )
            .await?;
            successful_body("re-ask account/check-email", &asked);
            if await_email_status(&driver, taken).await? == "active" {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "activation never refreshed the answer; it still reads {:?}",
                await_email_status(&driver, taken).await?,
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        driver.quit().await?;
        Ok(())
    }

    /// An address that already has an account must offer to SIGN IN.
    ///
    /// Sending someone with an account through a creation ceremony
    /// leaves an orphan passkey in their authenticator and fails at the
    /// end, so the button has to route on the answer rather than assume.
    #[dialog_common::test]
    async fn it_offers_sign_in_for_an_address_that_already_has_an_account(
        env: TestEnvironment,
    ) -> Result<()> {
        // Register the address in a profile of its own, then ask about
        // it from a fresh one. The share action that raises the cluster is
        // only offered while THIS browser has no account, so a profile
        // that just signed up cannot reach the cluster to ask anything —
        // and the question here is what the lookup says about an address
        // someone else already holds.
        let owner = driver_with_prf(&env).await?;
        let taken = "taken@example.com";
        sign_up(&owner, &env, taken).await?;
        owner.quit().await?;

        let driver = driver_with_prf(&env).await?;
        driver.goto(env.tonk_web.as_str()).await?;

        open_register_dialog_from_a_space(&driver, &env, "Signed In").await?;
        type_into_register_dialog(&driver, taken).await?;
        let label = await_register_action(&driver, "sign in with passkey").await?;
        assert_eq!(
            label, "sign in with passkey",
            "a registered address must offer sign-in, not a second signup",
        );

        driver.quit().await?;
        Ok(())
    }

    /// Mobile WebAuthn providers require the assertion to begin in the turn
    /// that handled the person's tap. Deferring `credentials.get()` through a
    /// spawned Rust future leaves the dialog saying "waiting" while iOS never
    /// raises its passkey sheet.
    #[dialog_common::test]
    async fn it_starts_login_passkey_before_the_activating_click_returns(
        env: TestEnvironment,
    ) -> Result<()> {
        let owner = driver_with_prf(&env).await?;
        let taken = "tap-bound@example.com";
        sign_up(&owner, &env, taken).await?;
        owner.quit().await?;

        let driver = driver_with_prf(&env).await?;
        driver.goto(env.tonk_web.as_str()).await?;
        open_register_dialog_from_a_space(&driver, &env, "Tap Bound").await?;
        type_into_register_dialog(&driver, taken).await?;
        await_register_action(&driver, "sign in with passkey").await?;

        let started_in_click = driver
            .execute(
                r##"let activatingClick = true;
                   let observed = null;
                   Object.defineProperty(navigator.credentials, "get", {
                     configurable: true,
                     value: () => {
                       observed = activatingClick;
                       return Promise.reject(new DOMException(
                         "controlled passkey rejection", "NotAllowedError"
                       ));
                     }
                   });
                   document.querySelector("#tonk-register-action").click();
                   activatingClick = false;
                   return observed;"##,
                Vec::new(),
            )
            .await?;
        assert_eq!(
            started_in_click.json(),
            &serde_json::Value::Bool(true),
            "credentials.get must start before the activating click returns"
        );

        driver.quit().await?;
        Ok(())
    }

    /// A passkey login from a fresh browser finishes only once the account's
    /// portable name is available, then returns straight to the complete Hub.
    /// Login leaves the ceremony automatically, without a return-action click.
    #[cfg(feature = "integration-tests")]
    #[dialog_common::test]
    async fn it_returns_a_new_browser_login_to_the_synced_hub(env: TestEnvironment) -> Result<()> {
        const EMAIL: &str = "return-to-hub@example.com";
        const NAME: &str = "Jack";

        let (owner, authenticator) = driver_with_prf_authenticator(&env).await?;
        sign_up(&owner, &env, EMAIL).await?;
        let renamed = post_json(
            &owner,
            "/api/account/display-name",
            serde_json::json!({ "name": NAME }),
        )
        .await?;
        assert_eq!(successful_body("name the account", &renamed)["name"], NAME);
        successful_body(
            "publish the account name",
            &post_json(&owner, "/api/sync", serde_json::json!({})).await?,
        );

        let (second, _second_authenticator) =
            second_device_with_same_passkey(&env, &owner, &authenticator).await?;
        wait_for_service_worker(&second).await?;
        raise_cluster_from_hub(&second, &env).await?;
        type_into_register_dialog(&second, EMAIL).await?;
        await_register_action(&second, "sign in with passkey").await?;
        click_register_action(&second).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        while second.find(By::Css("#tonk-register")).await.is_ok() {
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "login left the registration ceremony standing"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        wait_for_service_worker(&second).await?;
        await_url_path(&second, "/").await?;
        anyhow::ensure!(
            second.find(By::Css("#tonk-register")).await.is_err(),
            "login must leave the registration ceremony automatically"
        );
        await_account_name(&second, NAME).await?;

        enter_hub(&second).await?;
        assert!(
            element(&second, "[data-spaces-view]")
                .await?
                .is_displayed()
                .await?,
            "return to hub must restore the spaces stack without a second click"
        );
        assert_eq!(
            element(&second, "[data-return-spaces]")
                .await?
                .attr("aria-current")
                .await?
                .as_deref(),
            Some("page")
        );
        wait_for_text(&second, "[data-account-label]", NAME).await?;

        owner.quit().await?;
        second.quit().await?;
        Ok(())
    }

    #[cfg(feature = "integration-tests")]
    #[dialog_common::test]
    async fn profile_library_repairs_claims_from_an_old_account_writer(
        env: TestEnvironment,
    ) -> Result<()> {
        const EMAIL: &str = "profile-library-upgrade@example.com";
        const NAME: &str = "Profile Library Owner";
        const SPACE: &str = "Profile Library Sentinel";

        let (generation_a, generation_b) =
            crate::service_worker_upgrade::tests::prepare_profile_library_generations(&env)?;
        let (owner, authenticator) = driver_with_prf_authenticator(&env).await?;
        crate::service_worker_upgrade::tests::wait_for_complete_generation(
            &owner,
            &generation_a,
            None,
            None,
        )
        .await?;
        sign_up(&owner, &env, EMAIL).await?;
        successful_body(
            "name the account",
            &post_json(
                &owner,
                "/api/account/display-name",
                serde_json::json!({ "name": NAME }),
            )
            .await?,
        );
        let _space = create_space(&owner, SPACE).await?;
        successful_body(
            "publish the populated historical profile",
            &post_json(&owner, "/api/sync", serde_json::json!({})).await?,
        );
        goto(&owner, env.tonk_web.as_str()).await?;
        enter_hub(&owner)
            .await
            .context("old-writer scenario: mount owner Hub")?;
        wait_for_text_containing(&owner, "body", "no spaces yet").await?;
        wait_for_text_containing(&owner, "body", SPACE).await?;
        owner.enter_default_frame().await?;

        let (old_writer, _old_authenticator) =
            second_device_with_same_passkey(&env, &owner, &authenticator).await?;
        crate::service_worker_upgrade::tests::wait_for_complete_generation(
            &old_writer,
            &generation_a,
            None,
            None,
        )
        .await?;
        crate::service_worker_upgrade::tests::cached_profile_library_digest(
            &old_writer,
            &generation_a,
        )
        .await?;
        // This scenario needs a genuinely historical writer even after the
        // other device upgrades. Pin only this browser's deployment assets;
        // account traffic and the real worker lifecycle remain untouched.
        old_writer
            .add_cookie(Cookie::new("tonk-test-generation", "a"))
            .await?;
        raise_cluster_from_hub(&old_writer, &env).await?;
        run_cluster_login(&old_writer, EMAIL).await?;
        let old_health = get_json(&old_writer, "/api/health").await?;
        anyhow::ensure!(
            old_health["body"]["build"] == generation_a.build,
            "the competing writer did not remain on generation A: {old_health}"
        );
        crate::service_worker_upgrade::tests::cached_profile_library_digest(
            &old_writer,
            &generation_a,
        )
        .await?;

        crate::service_worker_upgrade::tests::promote_second_generation(&env)?;
        owner.enter_default_frame().await?;
        owner.refresh().await?;
        crate::service_worker_upgrade::tests::wait_for_complete_generation(
            &owner,
            &generation_b,
            None,
            Some(&generation_a.build),
        )
        .await?;
        goto(&owner, env.tonk_web.as_str()).await?;
        enter_hub(&owner)
            .await
            .context("old-writer scenario: mount owner Hub")?;
        wait_for_text_without(&owner, "body", "no spaces yet").await?;
        wait_for_text_containing(&owner, "body", SPACE).await?;
        owner.enter_default_frame().await?;

        successful_body(
            "publish stale profile claims from generation A",
            &post_json(&old_writer, "/api/sync", serde_json::json!({})).await?,
        );
        crate::service_worker_upgrade::tests::cached_profile_library_digest(
            &old_writer,
            &generation_a,
        )
        .await?;
        goto(&old_writer, env.tonk_web.as_str()).await?;
        enter_hub(&old_writer)
            .await
            .context("old-writer scenario: mount historical writer Hub after current deployment")?;
        wait_for_text_containing(&old_writer, "body", "no spaces yet").await?;
        wait_for_text_containing(&old_writer, "body", SPACE).await?;
        old_writer.enter_default_frame().await?;
        successful_body(
            "repair stale profile claims on generation B",
            &post_json(&owner, "/api/sync", serde_json::json!({})).await?,
        );
        goto(&owner, env.tonk_web.as_str()).await?;
        enter_hub(&owner)
            .await
            .context("old-writer scenario: mount owner Hub")?;
        wait_for_text_without(&owner, "body", "no spaces yet").await?;
        wait_for_text_containing(&owner, "body", SPACE).await?;
        owner.enter_default_frame().await?;
        await_account_name(&owner, NAME).await?;

        old_writer.quit().await?;
        successful_body(
            "settle the first unchanged current sweep",
            &post_json(&owner, "/api/sync", serde_json::json!({})).await?,
        );
        successful_body(
            "settle the second unchanged current sweep",
            &post_json(&owner, "/api/sync", serde_json::json!({})).await?,
        );
        owner.quit().await?;
        Ok(())
    }

    /// The tap-bound assertion hands clone-safe PRF bytes to the worker,
    /// never `CryptoKey` handles. Keep the real virtual-authenticator
    /// ceremony and intercept only the final service-worker post.
    #[cfg(feature = "integration-tests")]
    #[dialog_common::test]
    async fn it_posts_prf_bytes_after_the_tap_bound_assertion(env: TestEnvironment) -> Result<()> {
        const EMAIL: &str = "byte-handoff@example.com";

        let (owner, authenticator) = driver_with_prf_authenticator(&env).await?;
        sign_up(&owner, &env, EMAIL).await?;
        let (driver, _authenticator) =
            second_device_with_same_passkey(&env, &owner, &authenticator).await?;
        owner.quit().await?;

        wait_for_service_worker(&driver).await?;
        raise_cluster_from_hub(&driver, &env).await?;
        type_into_register_dialog(&driver, EMAIL).await?;
        await_register_action(&driver, "sign in with passkey").await?;

        driver
            .execute(
                r#"
                window.__tonkCustodyHandoff = null;
                const original = ServiceWorker.prototype.postMessage;
                ServiceWorker.prototype.postMessage = function(message, transfer) {
                    if (message && message.type === "custody") {
                        const port = transfer && transfer[0];
                        window.__tonkCustodyHandoff = {
                            keyIsBytes: message.key instanceof Uint8Array,
                            kekIsBytes: message.kek instanceof Uint8Array,
                            keyLength: message.key && message.key.length,
                            kekLength: message.kek && message.kek.length,
                            keyIsCryptoKey: typeof CryptoKey !== "undefined"
                                && message.key instanceof CryptoKey,
                            kekIsCryptoKey: typeof CryptoKey !== "undefined"
                                && message.kek instanceof CryptoKey,
                            replyPortPresent: port instanceof MessagePort,
                            transferCount: transfer ? transfer.length : 0,
                        };
                        port.postMessage({ ok: { credentialId: message.credentialId } });
                        return;
                    }
                    return original.apply(this, arguments);
                };
                "#,
                Vec::new(),
            )
            .await?;

        click_register_action(&driver).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let observed = loop {
            let observed = driver
                .execute("return window.__tonkCustodyHandoff;", Vec::new())
                .await?;
            if !observed.json().is_null() {
                break observed.json().clone();
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the real passkey assertion never posted a custody handoff"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };

        assert_eq!(observed["keyIsBytes"], true);
        assert_eq!(observed["kekIsBytes"], true);
        assert_eq!(observed["keyLength"], 32);
        assert_eq!(observed["kekLength"], 32);
        assert_eq!(observed["keyIsCryptoKey"], false);
        assert_eq!(observed["kekIsCryptoKey"], false);
        assert_eq!(observed["replyPortPresent"], true);
        assert_eq!(observed["transferCount"], 1);

        driver.quit().await?;
        Ok(())
    }

    /// A late answer must not render as an answer about what is typed
    /// now.
    ///
    /// The lookups are debounced and run concurrently, so an answer
    /// about a half-typed address can land after a later one. The row
    /// carries the address it is about precisely so the dialog can tell
    /// them apart.
    #[dialog_common::test]
    async fn it_ignores_an_answer_about_an_address_that_was_edited_away(
        env: TestEnvironment,
    ) -> Result<()> {
        // Registered elsewhere, for the same reason as
        // `it_offers_sign_in_for_an_address_that_already_has_an_account`:
        // a profile with its own account is never offered the row that
        // raises the cluster.
        let owner = driver_with_prf(&env).await?;
        let taken = "taken@example.com";
        sign_up(&owner, &env, taken).await?;
        owner.quit().await?;

        let driver = driver_with_prf(&env).await?;
        driver.goto(env.tonk_web.as_str()).await?;
        open_register_dialog_from_a_space(&driver, &env, "Edited Away").await?;

        // Ask about the registered address, then immediately edit to one
        // nobody has. The first answer ("Sign in") is in flight when the
        // second is asked for.
        type_into_register_dialog(&driver, taken).await?;
        type_into_register_dialog(&driver, "someone-else-entirely@example.com").await?;

        let label = await_register_action(&driver, "make account").await?;
        assert_eq!(
            label, "make account",
            "the dialog must answer about what is typed now, not what was typed before",
        );

        driver.quit().await?;
        Ok(())
    }

    /// The id of whatever currently has focus.
    async fn focused_element_id(driver: &WebDriver) -> Result<String> {
        let id = driver
            .execute(r##"return document.activeElement?.id || "";"##, Vec::new())
            .await?;
        Ok(id.json().as_str().unwrap_or_default().to_owned())
    }

    /// Wait for the top document to land on `path`, whatever the query.
    /// Wait for the account's chosen name to replicate.
    ///
    /// Login now ends at CUSTODY RECOVERY: the account's own facts arrive
    /// behind it, and the Hub's account cell subscribes to the name and
    /// holds a skeleton until it lands. Asserting the name the instant
    /// the ceremony leaves tests the old contract, where login blocked
    /// until the whole account had hydrated.
    async fn await_account_name(driver: &WebDriver, expected: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let summary = account_summary(driver).await?;
            if summary["body"]["displayName"] == expected {
                return Ok(());
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the account name never replicated; last read {summary}"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn await_url_path(driver: &WebDriver, path: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            driver.enter_default_frame().await?;
            let url = driver.current_url().await?;
            if url.path() == path {
                return Ok(());
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the page never landed on {path}; it is at {url}"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Wait until the address bar contains `fragment`.
    async fn await_url_containing(driver: &WebDriver, fragment: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let url = driver.current_url().await?;
            if url.as_str().contains(fragment) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!("never navigated to {fragment}; still at {url}"));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Wait for a space key that was not there before, and return it.
    async fn await_new_space(driver: &WebDriver, before: &[String]) -> Result<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let now = space_keys(driver).await?;
            if let Some(key) = now.iter().find(|key| !before.contains(key)) {
                return Ok(key.clone());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!(
                    "no space was created; before={before:?} now={now:?}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Wait for a row to read `expected`.
    ///
    /// A row's value changes as its step advances (`awaiting
    /// confirmation` → `verified`), so the value is the observation and
    /// settledness alone is not.
    async fn await_row_value(driver: &WebDriver, noun: &str, expected: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut last = String::new();
        loop {
            last = await_settled_row(driver, noun).await.unwrap_or(last);
            if last == expected {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!(
                    "the {noun:?} row never reached {expected:?}; it reads {last:?}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Read a settled row's value by its noun.
    ///
    /// A row settles when its step completes: the noun stays and the
    /// value becomes a record (`passkey  Chrome on macOS`). Waiting on
    /// the value is how a step's completion is observed.
    async fn await_settled_row(driver: &WebDriver, noun: &str) -> Result<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        let mut last;
        loop {
            let value = driver
                .execute(
                    r##"
                    const noun = arguments[0];
                    // LAST match, not first: the ceremony stacks rows as
                    // it advances, and more than one can carry the same
                    // noun — the address row says which address, and the
                    // row below it says where its confirmation got to.
                    // The newest is the step being reported on.
                    let seen = "";
                    for (const row of document.querySelectorAll("#tonk-register .register-record")) {
                        const k = row.querySelector(".k");
                        if (!k || k.textContent.trim() !== noun) continue;
                        const v = row.querySelector(".v");
                        // A row still being edited holds an input; a
                        // settled one holds text.
                        if (!v || v.querySelector("input")) continue;
                        seen = v.textContent.trim();
                    }
                    return seen;
                    "##,
                    vec![serde_json::json!(noun)],
                )
                .await?;
            last = value.json().as_str().unwrap_or_default().to_owned();
            if !last.is_empty() {
                return Ok(last);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!("the {noun:?} row never settled"));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Type into the row named `noun` and commit it with Enter.
    async fn type_into_settled_row(driver: &WebDriver, noun: &str, value: &str) -> Result<()> {
        // The row unfolds a beat after the step before it settles — the
        // ceremony reads the account summary between "email · verified"
        // and asking for a name — so an absent row is waited out rather
        // than failed on the first look.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let outcome = driver
                .execute_async(
                    r##"
                    const done = arguments[arguments.length - 1];
                    const [noun, value] = [arguments[0], arguments[1]];
                    const contained = !!document.querySelector('#tonk-register:is([data-fabb-task], [data-account-task])');
                    for (const row of document.querySelectorAll("#tonk-register .fabb-field")) {
                        const k = row.querySelector(".k");
                        const label = k?.textContent.trim();
                        if (label !== noun && !(contained && noun === 'display name' &&
                            label === 'what should people call you?')) continue;
                        const input = row.querySelector("input");
                        if (!input) return done({ error: noun + " row takes no input" });
                        input.focus();
                        input.value = value;
                        input.dispatchEvent(new Event("input", { bubbles: true }));
                        input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
                        return done({ ok: true });
                    }
                    done({ error: "no row named " + noun });
                    "##,
                    vec![serde_json::json!(noun), serde_json::json!(value)],
                )
                .await?;
            let outcome = outcome.json().clone();
            match outcome.get("error").and_then(|error| error.as_str()) {
                None => return Ok(()),
                Some(error) if error.starts_with("no row named") => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(anyhow!("could not fill the {noun:?} row: {error}"));
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                Some(error) => return Err(anyhow!("could not fill the {noun:?} row: {error}")),
            }
        }
    }

    /// Wait for the narrator to say something containing `fragment`.
    async fn await_narrator_containing(driver: &WebDriver, fragment: &str) -> Result<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        let mut last;
        loop {
            let text = driver
                .execute(
                    r##"const p = document.querySelector("#tonk-register-status");
                       return p ? (p.textContent || "").trim() : "";"##,
                    Vec::new(),
                )
                .await?;
            last = text.json().as_str().unwrap_or_default().to_owned();
            if last.to_lowercase().contains(&fragment.to_lowercase()) {
                return Ok(last);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!(
                    "the narrator never said {fragment:?}; it reads {last:?}",
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Watch what the page copies.
    ///
    /// Installed BEFORE the copy runs, because reading the clipboard
    /// back is not available here: the permission is not granted to the
    /// harness, and granting it over CDP did not change the answer. What
    /// the page passes to `writeText` is the same string the person ends
    /// up with, and it is observable.
    async fn watch_clipboard(driver: &WebDriver) -> Result<()> {
        driver
            .execute(
                r##"
                window.__tonkCopied = "";
                const clipboard = navigator.clipboard;
                const write = clipboard.writeText.bind(clipboard);
                clipboard.writeText = (text) => {
                    window.__tonkCopied = text;
                    return write(text).catch(() => {});
                };
                "##,
                Vec::new(),
            )
            .await?;
        Ok(())
    }

    /// What the page passed to `writeText`, once it has.
    async fn copied_text(driver: &WebDriver) -> Result<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let text = driver
                .execute(r##"return window.__tonkCopied || "";"##, Vec::new())
                .await?;
            let text = text.json().as_str().unwrap_or_default().to_owned();
            if !text.is_empty() {
                return Ok(text);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!("the page never copied anything"));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    #[cfg(feature = "connection-invites")]
    async fn click_agent_connection_action(driver: &WebDriver) -> Result<()> {
        enter_guest(driver).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let opened = driver.execute(
                r#"const bar = document.querySelector('tonk-fab');
                   const agent = bar?.querySelector('tonk-agent-panel');
                   const root = bar?.shadowRoot;
                   if (!agent || typeof agent.__tonkReset !== 'function' ||
                       bar.hasAttribute('data-account-required') ||
                       !root?.querySelector('.space') || !root?.querySelector('.agent')) return false;
                   root.querySelector('.space').click();
                   root.querySelector('.agent').click();
                   return !root.querySelector('#agent-panel').hidden;"#,
                Vec::new(),
            ).await?;
            if opened.json() == true {
                driver.enter_default_frame().await?;
                return Ok(());
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the bar never offered its agent connection action"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    #[cfg(feature = "connection-invites")]
    async fn await_agent_connection_ready(driver: &WebDriver, space: &str) -> Result<()> {
        await_agent_connection_ready_after(driver, space, None).await
    }

    #[cfg(feature = "connection-invites")]
    async fn await_agent_connection_ready_after(
        driver: &WebDriver,
        space: &str,
        previous_link: Option<&str>,
    ) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            enter_guest(driver).await?;
            let state = driver
                .execute(
                    r#"const bar = document.querySelector('tonk-fab');
                   const root = bar?.shadowRoot;
                   const panel = root?.querySelector('#agent-panel');
                   const prompt = panel?.querySelector('.panel-copytext')?.textContent || '';
                   return {
                     visible: !!panel && !panel.hidden,
                     space: bar?.querySelector('tonk-agent-panel')?.getAttribute('space'),
                     ready: ['.agent-copy-link', '.agent-copy-prompt'].every(selector => {
                       const button = panel?.querySelector(selector);
                       return !!button && !button.hidden && !button.disabled;
                     }),
                     scoped: prompt.includes('#tonk-agent-v2='),
                     fresh: !arguments[0] || !prompt.includes(arguments[0]),
                     status: panel?.querySelector('.agent-status')?.textContent
                   };"#,
                    vec![serde_json::json!(previous_link)],
                )
                .await?;
            driver.enter_default_frame().await?;
            let last = state.json();
            if last["visible"] == true
                && last["space"] == space
                && last["ready"] == true
                && last["scoped"] == true
                && last["fresh"] == true
            {
                return Ok(());
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "agent connection did not become ready for {space}: {last}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    #[cfg(feature = "connection-invites")]
    async fn copy_agent_connection_text(driver: &WebDriver, selector: &str) -> Result<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            enter_guest(driver).await?;
            watch_clipboard(driver).await?;
            // Readiness can change after the invitation wait while the guest
            // reconciles its panel. Check the current control and click it in
            // the same script, without carrying a stale ready state forward.
            let clicked = driver
                .execute(
                    r#"const root = document.querySelector('tonk-fab')?.shadowRoot;
                       const panel = root?.querySelector('#agent-panel');
                       const button = root?.querySelector(arguments[0]);
                       const state = {
                         visible: !!panel && !panel.hidden,
                         present: !!button,
                         hidden: button?.hidden ?? null,
                         disabled: button?.disabled ?? null,
                         clicked: false
                       };
                       if (state.visible && button && !button.hidden && !button.disabled) {
                         button.click();
                         state.clicked = true;
                       }
                       return state;"#,
                    vec![serde_json::json!(selector)],
                )
                .await?;
            if clicked.json()["clicked"] == true {
                let text = copied_text(driver).await?;
                driver.enter_default_frame().await?;
                return Ok(text);
            }
            driver.enter_default_frame().await?;
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "agent copy control did not become ready: {selector}: {}",
                clicked.json()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    #[cfg(feature = "connection-invites")]
    async fn copy_agent_connection_prompt(driver: &WebDriver) -> Result<String> {
        copy_agent_connection_text(driver, "#agent-panel .agent-copy-prompt").await
    }

    #[cfg(feature = "connection-invites")]
    async fn copy_agent_connection_link(driver: &WebDriver) -> Result<String> {
        let link = copy_agent_connection_text(driver, "#agent-panel .agent-copy-link").await?;
        let url = url::Url::parse(&link).context("copied agent link is not a URL")?;
        anyhow::ensure!(
            url.path() == "/agent/"
                && url
                    .fragment()
                    .is_some_and(|fragment| fragment.starts_with("tonk-agent-v2=")),
            "copied agent link has no scoped invitation"
        );
        Ok(link)
    }

    /// The cluster's action row label, or empty while it is folded.
    async fn register_action_label(driver: &WebDriver) -> Result<String> {
        let label = driver
            .execute(
                r##"const a = document.querySelector("#tonk-register-action");
                   if (!a || a.hasAttribute("hidden")) return "";
                   return (a.textContent || "").trim();"##,
                Vec::new(),
            )
            .await?;
        Ok(label.json().as_str().unwrap_or_default().to_owned())
    }

    /// Click the cluster's action row.
    async fn click_register_action(driver: &WebDriver) -> Result<()> {
        let outcome = driver
            .execute_async(
                r##"
                const done = arguments[arguments.length - 1];
                const a = document.querySelector("#tonk-register-action");
                if (!a) return done({ error: "no action row" });
                if (a.hasAttribute("hidden")) return done({ error: "the action row is folded" });
                a.click();
                done({ ok: true });
                "##,
                Vec::new(),
            )
            .await?;
        let value = outcome.json().clone();
        if let Some(error) = value.get("error").and_then(|error| error.as_str()) {
            return Err(anyhow!("could not run the step: {error}"));
        }
        Ok(())
    }

    /// Wait for the virtual authenticator to hold `expected` credentials.
    async fn await_credential_count(
        driver: &WebDriver,
        authenticator_id: &str,
        expected: usize,
    ) -> Result<usize> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        let mut last;
        loop {
            last = credential_count(driver, authenticator_id).await?;
            if last >= expected {
                return Ok(last);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!(
                    "no passkey ceremony ran: the authenticator still holds {last} \
                     credential(s), expected {expected}",
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Wait for the interrupted share to finish and hand over a link.
    ///
    /// Read from PROFILE main, keyed by the space. The row moved off the
    /// space's branch: the Hub renders one share control per row, and a
    /// control subscribed to the space made merely listing spaces query
    /// into each one — which mounts it, so opening the Hub replicated the
    /// whole account. The dialog reads the same row to fill the
    /// clipboard, so this is the row the person ends up with, not a proxy
    /// for it.
    async fn await_share_link(driver: &WebDriver, space: &str) -> Result<String> {
        let ask = serde_json::json!({
            "predicate": { "with": {
                "status": {
                    "the": "xyz.tonk.invite/status", "as": "Entity", "cardinality": "one"
                },
                "url": {
                    "the": "xyz.tonk.invite/url", "as": "Text",
                    "cardinality": "one", "optional": true
                }
            } },
            "terms": {
                "this": space,
                "status": { "?": { "name": "status" } },
                "url": { "?": { "name": "url" } }
            }
        });
        let endpoint = format!(
            "/api/repository/profile:tonk/branch/{}/query",
            active_branch(driver).await?
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let rows = post_json(driver, &endpoint, ask.clone()).await?;
            if let Some(link) = rows["body"].as_array().and_then(|rows| {
                rows.iter().find_map(|row| {
                    row["fields"]["url"]
                        .as_str()
                        .or_else(|| row["url"].as_str())
                        .filter(|url| !url.is_empty())
                })
            }) {
                return Ok(link.to_owned());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!(
                    "registering never finished the share it interrupted: \
                     no invite link. {space} answered: {rows}",
                ));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Open the bar's space actions before choosing a share action.
    async fn open_space_actions(driver: &WebDriver) -> Result<()> {
        enter_guest(driver).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let outcome = driver
                .execute(
                    r##"
                    const bar = document.querySelector("tonk-fab");
                    if (!bar || !bar.shadowRoot) return false;
                    const cell = bar.shadowRoot.querySelector('.space');
                    if (!cell) return false;
                    if (bar.shadowRoot.querySelector('.run')?.hasAttribute('hidden')) cell.click();
                    return true;
                    "##,
                    Vec::new(),
                )
                .await?;
            if outcome.json().as_bool() == Some(true) {
                driver.enter_default_frame().await?;
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                driver.enter_default_frame().await?;
                return Err(anyhow!("the bar never showed its space actions"));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Take the account gate or the ready copy action in the FABB shadow root.
    async fn click_share_action(driver: &WebDriver, action: &str) -> Result<()> {
        enter_guest(driver).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let outcome = driver
                .execute(
                    r##"
                    const action = arguments[0];
                    const bar = document.querySelector("tonk-fab");
                    const root = bar?.shadowRoot;
                    const share = root?.querySelector('.share');
                    if (!share) return { error: "no share action" };
                    const accountRequired = bar.hasAttribute('data-account-required');
                    if (action === 'account' && !accountRequired) return { error: 'account already ready' };
                    if (action === 'link' && accountRequired) return { error: 'account still required' };
                    if (root.querySelector('.run')?.hasAttribute('hidden')) root.querySelector('.space').click();
                    share.click();
                    if (action === 'account') {
                        const gate = root.querySelector('#share-panel');
                        const continueButton = root.querySelector('.share-continue');
                        if (!gate || gate.hasAttribute('hidden') || !continueButton) {
                            return { error: 'account gate did not open' };
                        }
                        continueButton.click();
                    }
                    return { ok: true };
                    "##,
                    vec![serde_json::json!(action)],
                )
                .await?;
            let value = outcome.json().clone();
            if value.get("ok").is_some() {
                // Back to the top page. A helper that leaves the driver
                // inside the guest hands the next one a context where
                // `navigator.serviceWorker.controller` is null and the
                // account UI does not exist — which reads as the worker
                // never taking control, from a page it never claimed.
                driver.enter_default_frame().await?;
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                let reason = value
                    .get("error")
                    .and_then(|error| error.as_str())
                    .unwrap_or("unknown");
                driver.enter_default_frame().await?;
                return Err(anyhow!("could not click the share action: {reason}"));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Whether the FABB share action currently opens an account gate or copies.
    async fn share_action_offered(driver: &WebDriver) -> Result<Option<String>> {
        enter_guest(driver).await?;
        let outcome = driver
            .execute(
                r##"
                const bar = document.querySelector("tonk-fab");
                if (!bar) return null;
                if (!bar.shadowRoot?.querySelector('.share') || bar.hasAttribute('data-unknown-space')) return null;
                return bar.hasAttribute('data-account-required') ? "account" : "link";
                "##,
                Vec::new(),
            )
            .await?;
        driver.enter_default_frame().await?;
        Ok(outcome.json().as_str().map(str::to_owned))
    }

    /// Read the copy action's state from its visible shadow-root button.
    async fn share_action_state(driver: &WebDriver) -> Result<Option<String>> {
        enter_guest(driver).await?;
        let outcome = driver
            .execute(
                r##"
                const bar = document.querySelector("tonk-fab");
                return bar?.shadowRoot?.querySelector('.share')?.getAttribute('data-share-state') ?? null;
                "##,
                Vec::new(),
            )
            .await?;
        driver.enter_default_frame().await?;
        Ok(outcome.json().as_str().map(str::to_owned))
    }

    /// Record what the FABB's share control hands the clipboard.
    ///
    /// Two reasons this is not [`watch_clipboard`]. It patches `write`, not
    /// `writeText`: `<tonk-share>` opens a `ClipboardItem` holding a PROMISE
    /// while the user activation is still live and resolves it when the mint
    /// returns, which is the only way to copy the result of an async
    /// operation. And it runs inside the sealed guest, because that is the
    /// document the bar lives in.
    ///
    /// Reading the hook rather than the real clipboard is not a shortcut
    /// around a permission. The write itself is refused here with
    /// `NotAllowedError: Document is not focused` — a headless window is
    /// never focused — so the control settles on `failed` in this harness
    /// however well it works in a real browser. What the control HANDED the
    /// clipboard is the product behaviour under test; whether this particular
    /// Chrome accepted it is the harness's business.
    async fn watch_guest_clipboard(driver: &WebDriver) -> Result<()> {
        enter_guest(driver).await?;
        driver
            .execute(
                r##"
                window.__tonkWrote = "";
                const clipboard = navigator.clipboard;
                const write = clipboard.write.bind(clipboard);
                clipboard.write = (items) => {
                    const item = items && items[0];
                    if (item && item.getType) {
                        item.getType("text/plain")
                            .then((blob) => blob.text())
                            .then((text) => { window.__tonkWrote = text; })
                            .catch(() => {});
                    }
                    // Hand the refusal back unchanged: the control has to see
                    // the same answer it would without this hook, or the test
                    // would be watching a flow nobody ships.
                    return write(items);
                };
                "##,
                Vec::new(),
            )
            .await?;
        driver.enter_default_frame().await?;
        Ok(())
    }

    /// The text the control handed the clipboard, once it has.
    async fn guest_copied_text(driver: &WebDriver) -> Result<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            enter_guest(driver).await?;
            let text = driver
                .execute(r##"return window.__tonkWrote || "";"##, Vec::new())
                .await?;
            driver.enter_default_frame().await?;
            let text = text.json().as_str().unwrap_or_default().to_owned();
            if !text.is_empty() {
                return Ok(text);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!("the bar never handed the clipboard anything"));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Wait for the copy action to leave its resting state.
    ///
    /// This is the assertion the FABB share regression needed and did not
    /// have. A share control bound to no space returns before dispatching
    /// anything, so the action sits on `idle` forever: no mint, no spinner,
    /// no refusal. Every other test in this file reached a share link
    /// through the registration ceremony's own button, which drives a
    /// different control, so all of them stayed green while picking
    /// "copy share link" from the bar did nothing at all.
    async fn await_share_action_working(driver: &WebDriver) -> Result<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut last;
        loop {
            last = share_action_state(driver).await?;
            match last.as_deref() {
                Some(state) if state != "idle" => return Ok(state.to_owned()),
                _ => {}
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!(
                    "the copy action never answered the click; it is showing {last:?}",
                ));
            }
            // Tighter than the usual 250ms: `copied` reverts to `idle`
            // after `COPIED_LINGER_MS`, so a slow poll could sample either
            // side of the whole answer and read an idle action as a dead one.
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Wait for the bar to offer `expected` (`account` or `link`).
    async fn await_share_action(driver: &WebDriver, expected: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut last;
        loop {
            last = share_action_offered(driver).await?;
            if last.as_deref() == Some(expected) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                let url = driver.current_url().await.ok().map(|url| url.to_string());
                enter_guest(driver).await?;
                let guest = driver
                    .execute(
                        r#"const bars = [...document.querySelectorAll('tonk-fab')];
                        return {
                            hub: !!document.querySelector('.hub-page'),
                            site: !!document.querySelector('tonk-site'),
                            fabDefined: !!customElements.get('tonk-fab'),
                            bars: bars.map((bar) => ({
                                connected: bar.isConnected,
                                attributes: Object.fromEntries([...bar.attributes].map(({name, value}) => [name, value])),
                                children: bar.childElementCount,
                                html: bar.innerHTML.slice(0, 500),
                                parent: bar.parentElement?.tagName ?? null,
                                ancestors: (() => {
                                    const tags = [];
                                    for (let node = bar.parentElement; node; node = node.parentElement) {
                                        tags.push(node.tagName.toLowerCase());
                                    }
                                    return tags;
                                })(),
                            })),
                            text: (document.body?.innerText || '').slice(0, 500),
                        };"#,
                        Vec::new(),
                    )
                    .await
                    .map(|value| value.json().clone())
                    .unwrap_or(serde_json::Value::Null);
                driver.enter_default_frame().await?;
                return Err(anyhow!(
                    "the bar never offered {expected:?}; it is showing {last:?}; url={url:?}; guest={guest}",
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Get to the registration cluster through the FABB's share account gate.
    async fn open_register_dialog(driver: &WebDriver) -> Result<()> {
        click_share_action(driver, "account").await?;
        await_register_dialog(driver).await
    }

    /// Raise the cluster from a space of its own.
    ///
    /// The bar is a space's control, so the Hub has no `tonk-fab` and no
    /// share action to take — reaching for one there fails with "no bar".
    /// A test that only wants the cluster still has to come at it the
    /// way a person does: from inside a space, through share.
    async fn open_register_dialog_from_a_space(
        driver: &WebDriver,
        env: &TestEnvironment,
        name: &str,
    ) -> Result<()> {
        // `create_space` answers with the full DID, so the path takes it
        // whole: prefixing `did:key:` again names a space that does not
        // exist, and the page then has nothing to raise a share from.
        let key = create_space(driver, name).await?;
        driver
            .goto(env.tonk_web.join(&format!("space/{key}"))?.as_str())
            .await?;
        // Open the space actions before taking the account gate.
        open_space_actions(driver).await?;
        await_share_action(driver, "account").await?;
        open_register_dialog(driver).await
    }

    /// Wait for the registration cluster to be raised in the TOP page.
    ///
    /// It is raised there and nowhere else: WebAuthn needs a `window`
    /// and a user gesture, which neither the worker nor the profile
    /// frame has.
    async fn await_register_dialog(driver: &WebDriver) -> Result<()> {
        driver.enter_default_frame().await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let present = driver
                .execute(
                    r##"return !!document.querySelector("#tonk-register-email");"##,
                    Vec::new(),
                )
                .await?;
            if present.json().as_bool() == Some(true) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                // The raise crosses two realms — a guest row click, a
                // portal message, a top-page handler — and a plain
                // timeout says only that it did not arrive. Report both
                // ends so the next reader knows WHICH hop dropped it
                // rather than starting the bisect over.
                let diag = driver
                    .execute(
                        r##"
                        return {
                            url: location.href,
                            hasTonk: typeof window.tonk,
                            register: window.tonk && typeof window.tonk.register,
                            ids: Array.from(document.querySelectorAll("[id]"))
                                .map(n => n.id).filter(i => i.includes("register")),
                            dialogs: Array.from(document.querySelectorAll("dialog, .tonk-ceremony, .tonk-cluster"))
                                .map(n => n.tagName + "." + n.className),
                        };
                        "##,
                        Vec::new(),
                    )
                    .await
                    .map(|value| value.json().to_string())
                    .unwrap_or_else(|error| format!("diagnostic failed: {error}"));
                // And the guest side: did the row exist, was it hidden,
                // and does the guest have the bridge method the click
                // forwards through?
                enter_guest(driver).await?;
                let guest = driver
                    .execute(
                        r##"
                        const bar = document.querySelector("tonk-fab");
                        const share = bar?.shadowRoot?.querySelector('.share');
                        const hub = document.querySelector("hub-bar");
                        const menu = hub && hub.querySelector("hub-menu");
                        return {
                            hubBar: !!hub,
                            hubDefined: !!customElements.get("hub-bar"),
                            hubUnlinked: hub && typeof hub.unlinked === "function" ? hub.unlinked() : null,
                            hubTab: hub ? hub.getAttribute("tab") : null,
                            menuOpen: menu ? menu.getAttribute("open") : null,
                            addRow: !!document.querySelector("[data-add-profile]"),
                            bar: !!bar,
                            share: !!share,
                            accountRequired: bar?.hasAttribute('data-account-required') ?? null,
                            tonk: typeof window.tonk,
                            register: (window.tonk && typeof window.tonk.register) || null,
                            space: bar ? bar.getAttribute("space") : null,
                        };
                        "##,
                        Vec::new(),
                    )
                    .await
                    .map(|value| value.json().to_string())
                    .unwrap_or_else(|error| format!("guest diagnostic failed: {error}"));
                driver.enter_default_frame().await?;
                return Err(anyhow!(
                    "the share refusal never raised the cluster.\n  \
                     top page: {diag}\n  guest: {guest}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Type an address into the cluster's own input, the way a user
    /// does.
    ///
    /// An `input` event is what the lookup debounces on, so setting
    /// `.value` alone would ask nothing.
    async fn type_into_register_dialog(driver: &WebDriver, address: &str) -> Result<()> {
        let outcome = driver
            .execute_async(
                r##"
                const done = arguments[arguments.length - 1];
                const address = arguments[0];
                const field = document.querySelector("#tonk-register-email");
                if (!field) return done({ error: "no address field" });
                field.focus();
                field.value = address;
                field.dispatchEvent(new Event("input", { bubbles: true }));
                done({ ok: true });
                "##,
                vec![serde_json::json!(address)],
            )
            .await?;
        let value = outcome.json().clone();
        if let Some(error) = value.get("error").and_then(|error| error.as_str()) {
            return Err(anyhow!("could not type the address: {error}"));
        }
        Ok(())
    }

    /// Wait for the cluster's action row to offer `expected`.
    ///
    /// The row is hidden until the lookup answers, and its label IS the
    /// routing decision: "make account" for an address nobody has,
    /// "sign in with passkey" for one that is taken. Waiting on it
    /// asserts the whole loop — command dispatched, answer written,
    /// subscription delivered, cluster rendered.
    async fn await_register_action(driver: &WebDriver, expected: &str) -> Result<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut last;
        loop {
            let label = driver
                .execute(
                    r##"const a = document.querySelector("#tonk-register-action");
                       if (!a || a.hasAttribute("hidden")) return "";
                       return (a.textContent || "").trim();"##,
                    Vec::new(),
                )
                .await?;
            last = label.json().as_str().unwrap_or_default().to_owned();
            if last == expected {
                return Ok(last);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!(
                    "the cluster never offered {expected:?}; it shows {last:?}",
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Create a space from the Hub, the way a person does.
    ///
    /// Through WebDriver's frame switching, not
    /// `iframe.contentDocument`: the Hub renders in a SEALED guest at an
    /// opaque origin, so script in the outer page cannot reach its
    /// document at all — a reach-in returns `no guest frame` and says
    /// nothing about the app.
    async fn submit_hub_wizard(driver: &WebDriver) -> Result<()> {
        submit_hub_wizard_with(driver, "Untitled").await
    }

    /// Make a space from the inline row under the spaces line, then open
    /// it from its new row, the way a person goes on to it. The hub stays
    /// put after `make space`, so the helper presses the row's link.
    async fn open_hub_create(driver: &WebDriver) -> Result<()> {
        element(driver, "[data-spaces-sheet][data-list=ready]").await?;
        element(
            driver,
            "[data-account-link]:is([data-state=empty],[data-state=ready])",
        )
        .await?;
        if element(driver, "[data-start-sheet]")
            .await?
            .is_displayed()
            .await?
        {
            click(driver, "[aria-controls=help-body]").await?;
            click(driver, "[aria-controls=help-without]").await?;
            click(driver, "[data-start-create]").await
        } else {
            click(driver, "[data-spaces-sheet] [data-new-space]").await
        }
    }

    async fn submit_hub_wizard_with(driver: &WebDriver, name: &str) -> Result<()> {
        enter_hub(driver).await?;
        let before = driver
            .execute(
                "return [...document.querySelectorAll('.hub-row[data-space-subject]')] \
                   .map((row) => row.dataset.spaceSubject);",
                Vec::new(),
            )
            .await?
            .json()
            .clone();
        open_hub_create(driver).await?;
        let form = "space-create[data-inline] form[data-space-create-form]";
        wait_for_displayed(driver, &format!("{form} input[name=name]")).await?;
        element(driver, &format!("{form} input[name=name]"))
            .await?
            .send_keys(name)
            .await?;
        // Through `click`: the row's submit must be wired before the press,
        // or the space is never asked for.
        click(driver, &format!("{form} [data-space-create-submit]")).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let key = loop {
            enter_guest(driver).await?;
            let found = driver
                .execute(
                    "const before = new Set(arguments[0] || []); \
                     const row = [...document.querySelectorAll('.hub-row[data-space-subject]')] \
                       .find((row) => !before.has(row.dataset.spaceSubject)); \
                     return row ? row.dataset.spaceSubject : null;",
                    vec![before.clone()],
                )
                .await?;
            if let Some(key) = found.json().as_str() {
                break key.to_owned();
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!("no new hub row appeared after `make space`"));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        // Setup continues in this tab; the visible open action uses a new one.
        driver
            .execute(
                "window.tonk.navigate(document.querySelector(arguments[0]).getAttribute('href'))",
                vec![serde_json::json!(format!(
                    ".hub-row[data-space-subject='{key}'] .hub-launch"
                ))],
            )
            .await?;
        // Back to the top document: everything after this — the space
        // page, the bar, the cluster — lives there.
        driver.enter_default_frame().await?;
        Ok(())
    }

    /// Create a space the way the app does: dispatch the `space/create`
    /// transient and wait for the new key to appear in the profile.
    ///
    /// There is no creation endpoint to read a key from — a command's
    /// outcome lands as facts the page subscribes to, and the worker
    /// navigates the originating client itself — so a test discovers the
    /// key the way the Hub does, by watching the profile's space list.
    pub(crate) async fn create_space(driver: &WebDriver, name: &str) -> Result<String> {
        create_space_awaiting_remote(driver, name, false).await
    }

    /// [`create_space`], waiting for the remote to attach before
    /// returning.
    ///
    /// The handler creates the space, navigates the client, and attaches
    /// AFTER, so the navigation does not wait on the network — meaning
    /// the space appearing is not the attach having landed. A caller
    /// about to sync through that remote has to wait for it.
    async fn create_space_awaiting_remote(
        driver: &WebDriver,
        name: &str,
        expect_remote: bool,
    ) -> Result<String> {
        wait_for_service_worker(driver).await?;
        let branch = active_branch(driver).await?;
        let before = space_keys(driver).await?;
        // `name` alone: where a space syncs is the worker's to resolve
        // from the account's registration, and template seeding went
        // with the template libraries.
        let claim = tonk_worker_api::create_space_claim_json(name);
        let dispatched = post_json(
            driver,
            &format!("/api/repository/profile:tonk/branch/{branch}/transact"),
            claim,
        )
        .await?;
        successful_body("dispatch space/create", &dispatched);

        // Subscribe for the replica rather than re-reading the profile
        // listing on a timer: the space lands as a `Replica` fact on
        // profile main, and the subscription delivers it on commit.
        let known = serde_json::to_string(&before).unwrap_or_else(|_| "[]".to_owned());
        await_subscription(
            driver,
            &format!("/api/repository/profile:tonk/branch/{branch}/query"),
            tonk_worker::helpers::replica_concept_wire_query(),
            &format!(
                r#"const before = new Set({known});
                   const rows = frame.conclusions || frame.asserted || [];
                   return rows.some((row) => {{
                       const text = JSON.stringify(row);
                       return [...text.matchAll(/did:key:[A-Za-z0-9]+/g)]
                           .some((m) => !before.has(m[0].slice("did:key:".length))
                                     && !before.has(m[0]));
                   }});"#
            ),
            30_000,
        )
        .await
        .context("the created space never appeared on profile main")?;

        // The subscription says a replica landed; the listing says which
        // key it is, in the shape callers use.
        let key = space_keys(driver)
            .await?
            .into_iter()
            .find(|key| !before.contains(key))
            .ok_or_else(|| anyhow!("a replica landed but no new key is listed"))?;

        // The handler navigates the client and attaches the remote
        // AFTER, so the navigation does not wait on the network. The
        // space appearing is therefore not the attach having landed —
        // and a caller that asked for a remote is about to sync through
        // it. Wait for it here so every caller does not have to.
        //
        // The endpoint this replaced attached synchronously before
        // answering, which is why no caller needed this before.
        if expect_remote {
            // Subscribe rather than poll: the attach lands as a `Remote`
            // fact on the profile branch, and the subscription delivers
            // it the moment it commits.
            await_subscription(
                driver,
                &format!("/api/repository/profile:tonk/branch/{branch}/query"),
                tonk_worker::helpers::remote_concept_wire_query(),
                &format!(
                    r#"const rows = frame.conclusions || frame.asserted || [];
                       return rows.some((row) =>
                           JSON.stringify(row).includes({key:?}));"#
                ),
                30_000,
            )
            .await
            .with_context(|| format!("the requested remote never attached to '{key}'"))?;
        }
        Ok(key)
    }

    /// Every space key this profile lists.
    async fn space_keys(driver: &WebDriver) -> Result<Vec<String>> {
        let listed = get_json(driver, "/api/profile").await?;
        Ok(listed["body"]["space"]
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| entry["key"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn post_json(
        driver: &WebDriver,
        path: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let result = driver
            .execute_async(
                r#"
                const done = arguments[arguments.length - 1];
                fetch(arguments[0], {
                    method: "POST",
                    headers: { "content-type": "application/json" },
                    body: JSON.stringify(arguments[1]),
                }).then(async response => {
                    // A body is not always JSON — an empty 200, or an
                    // error page from something upstream of the worker.
                    // Reporting the status with the raw text says what
                    // happened; `json()` alone throws and hides it.
                    const text = await response.text();
                    let body;
                    try { body = text ? JSON.parse(text) : null; }
                    catch (_) { body = { raw: text }; }
                    done({ status: response.status, body });
                }).catch(error => done({ error: String(error) }));
                "#,
                vec![serde_json::json!(path), body],
            )
            .await?;
        Ok(result.json().clone())
    }

    /// POST a YAML document, the way `/evaluate` takes source.
    ///
    /// The JSON routes cannot make a replica write real content, and a
    /// replica with nothing to write never presigns — which is what made
    /// every status-code assertion in this file vacuous.
    async fn post_yaml(driver: &WebDriver, path: &str, body: &str) -> Result<serde_json::Value> {
        let result = driver
            .execute_async(
                r#"
                const done = arguments[arguments.length - 1];
                fetch(arguments[0], {
                    method: "POST",
                    headers: { "content-type": "application/yaml" },
                    body: arguments[1],
                }).then(async response => done({
                    status: response.status,
                    body: await response.text(),
                })).catch(error => done({ error: String(error) }));
                "#,
                vec![serde_json::json!(path), serde_json::json!(body)],
            )
            .await?;
        Ok(result.json().clone())
    }

    /// The account facts `/api/account/summary` used to return, read the
    /// way the app reads them now: a query against the profile branch.
    ///
    /// The route is gone — it answered by reading these very attributes
    /// off this very branch, so it was a second copy of what a query
    /// returns. Shaped like the old response (`status` + `body` with
    /// camelCase keys) so the assertions that consumed it still read.
    /// The branch the profile is on, as the worker reports it. Every
    /// account lives on a branch of its own, so a test that adds, leaves
    /// or switches accounts asks instead of assuming `main`.
    async fn active_branch(driver: &WebDriver) -> Result<String> {
        let profiles = get_json(driver, "/api/profiles").await?;
        successful_body("active branch", &profiles)["active"]
            .as_str()
            .map(str::to_owned)
            .context("profiles omitted the active branch")
    }

    async fn account_summary(driver: &WebDriver) -> Result<serde_json::Value> {
        let endpoint = format!(
            "/api/repository/profile:tonk/branch/{}/query",
            active_branch(driver).await?
        );
        let query = serde_json::json!({
            "predicate": { "with": {
                "email": {
                    "the": "xyz.tonk.account/customer-email",
                    "as": "Text", "cardinality": "one"
                }
            } },
            "terms": {
                "this": { "?": { "name": "this" } },
                "email": { "?": { "name": "email" } }
            }
        });
        let rows = post_json(driver, &endpoint, query).await?;
        let email = rows["body"]
            .as_array()
            .and_then(|rows| rows.first())
            .and_then(|row| row["fields"]["email"].as_str())
            .filter(|email| !email.trim().is_empty());

        let query = serde_json::json!({
            "predicate": { "with": {
                "name": {
                    "the": "xyz.tonk.account/display-name",
                    "as": "Text", "cardinality": "one"
                }
            } },
            "terms": {
                "this": { "?": { "name": "this" } },
                "name": { "?": { "name": "name" } }
            }
        });
        let rows = post_json(driver, &endpoint, query).await?;
        let display_name = rows["body"]
            .as_array()
            .and_then(|rows| rows.first())
            .and_then(|row| row["fields"]["name"].as_str())
            .filter(|name| !name.trim().is_empty());

        let query = serde_json::json!({
            "predicate": { "with": {
                "created_on": {
                    "the": "xyz.tonk.recovery/created-on",
                    "as": "Text", "cardinality": "one"
                },
                "created_at": {
                    "the": "xyz.tonk.recovery/created-at",
                    "as": "natural:64", "cardinality": "one"
                }
            } },
            "terms": {
                "this": { "?": { "name": "this" } },
                "created_on": { "?": { "name": "created_on" } },
                "created_at": { "?": { "name": "created_at" } }
            }
        });
        let rows = post_json(driver, &endpoint, query).await?;
        // Newest first, as the panel lists them.
        let passkey = rows["body"].as_array().and_then(|rows| {
            rows.iter()
                .max_by_key(|row| row["fields"]["created_at"].as_u64().unwrap_or(0))
                .map(|row| {
                    serde_json::json!({
                        "createdOn": row["fields"]["created_on"],
                        "createdAt": row["fields"]["created_at"],
                    })
                })
        });

        Ok(serde_json::json!({
            "status": 200,
            "body": {
                "email": email,
                "displayName": display_name,
                "passkey": passkey,
            }
        }))
    }

    async fn get_json(driver: &WebDriver, path: &str) -> Result<serde_json::Value> {
        let result = driver
            .execute_async(
                r#"
                const done = arguments[arguments.length - 1];
                fetch(arguments[0]).then(async response => done({
                    status: response.status,
                    body: await response.json(),
                })).catch(error => done({ error: String(error) }));
                "#,
                vec![serde_json::json!(path)],
            )
            .await?;
        Ok(result.json().clone())
    }

    /// Whether `driver`'s replica of `key` can see a bookmark named
    /// `bookmark` on the content branch.
    ///
    /// This is the only honest oracle for revocation. A status code from
    /// the guest's own worker reports what the worker did locally, which
    /// is decoupled from whether the access service served the upload —
    /// so only the OTHER party's view distinguishes a revoked invite from
    /// a working one.
    async fn owner_sees(driver: &WebDriver, key: &str, bookmark: &str) -> Result<bool> {
        // The `Name` concept's wire shape, inlined: `tonk_worker::helpers`
        // is feature-gated off in this build. `this` is the name entity,
        // derived by prefixing `id:` — the row carries that, never the
        // bare name string, so the match is on `id:<bookmark>`.
        let query = serde_json::json!({
            "terms": {
                "this": { "?": { "name": "this", "type": { "primitive": { "bits": 64 } } } },
                "entity": { "?": { "name": "entity", "type": { "primitive": { "bits": 64 } } } }
            },
            "predicate": {
                "with": {
                    "entity": {
                        "the": "db.name/referent",
                        "cardinality": "one",
                        "as": "Entity"
                    }
                }
            }
        });
        let response = post_json(
            driver,
            &format!("/api/repository/{key}/branch/main/query"),
            query,
        )
        .await?;
        let wanted = format!("id:{bookmark}");
        let rows = response["body"].as_array().cloned().unwrap_or_default();
        Ok(rows.iter().any(|row| {
            row["fields"]["this"].as_str() == Some(wanted.as_str())
                || row["this"].as_str() == Some(wanted.as_str())
        }))
    }

    /// Whether the owner's branch holds `description` on the attribute
    /// declared over the relation `the`.
    async fn owner_sees_description(
        driver: &WebDriver,
        key: &str,
        the: &str,
        description: &str,
    ) -> Result<bool> {
        let query = serde_json::json!({
            "terms": {
                "this": { "?": { "name": "this" } },
                "id": { "?": { "name": "id" } },
                "description": { "?": { "name": "description" } }
            },
            "predicate": {
                "with": {
                    "id": { "the": "db.attribute/id", "as": "text:" },
                    "description": { "the": "db.meta/description", "as": "text:" }
                }
            }
        });
        let response = post_json(
            driver,
            &format!("/api/repository/{key}/branch/main/query"),
            query,
        )
        .await?;
        let rows = response["body"].as_array().cloned().unwrap_or_default();
        let field = |row: &serde_json::Value, name: &str| {
            row["fields"][name]
                .as_str()
                .or_else(|| row[name].as_str())
                .map(str::to_owned)
        };
        Ok(rows.iter().any(|row| {
            field(row, "id").as_deref() == Some(the)
                && field(row, "description").as_deref() == Some(description)
        }))
    }

    fn successful_body<'a>(
        operation: &str,
        result: &'a serde_json::Value,
    ) -> &'a serde_json::Value {
        assert!(
            result.get("error").is_none(),
            "{operation} transport failed: {result}"
        );
        assert!(
            result["status"]
                .as_u64()
                .is_some_and(|status| (200..300).contains(&status)),
            "{operation} failed: {result}"
        );
        &result["body"]
    }

    fn active_profile_and_label(body: &serde_json::Value) -> Result<(String, String)> {
        let active = body["active"]
            .as_str()
            .context("profiles response omitted the active name")?;
        let entry = body["profiles"]
            .as_array()
            .and_then(|profiles| {
                profiles
                    .iter()
                    .find(|profile| profile["profileName"].as_str() == Some(active))
            })
            .context("profiles response omitted its active entry")?;
        let label = ["displayName", "email", "profileName"]
            .into_iter()
            .find_map(|field| {
                entry[field]
                    .as_str()
                    .filter(|value| !value.trim().is_empty())
            })
            .context("active profile has no display label")?;
        Ok((active.to_string(), label.to_string()))
    }

    /// A space created before activation stays LOCAL: no remote, no
    /// provisioning, and therefore no refused presign.
    ///
    /// A device has an account from first boot, so "an account exists"
    /// says nothing about whether the access service will serve a
    /// space. Until the emailed link is confirmed the service refuses
    /// both provisioning and presign, so wiring an upstream would
    /// produce a space that syncs to `subject is provisioned by an
    /// active customer (the subject is not provisioned)` on every
    /// attempt. The space works locally and the share button attaches
    /// sync later, once there is a provider to attach to.
    ///
    /// This replaces an earlier contract where the create queued its
    /// provisioning and replayed it at activation. That left the space
    /// wired to a remote it could not use for the whole waiting period,
    /// which is the 403 this gate exists to prevent.
    #[dialog_common::test]
    async fn it_creates_a_space_local_only_before_activation(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        let email = "queued@example.com";
        // Stop at Registered: the activation email is sent but unopened.
        enroll_only(&driver, &env, email).await?;
        // The ceremony is still standing, and it is what the person is
        // looking at, so it is where the unfinished step is named. The
        // panel's own pending banner is behind it, and only renders once
        // the cluster comes down — which this test never does.
        await_narrator_containing(&driver, "confirmation link").await?;

        // No remote in the request: the worker decides, the way the
        // create wizard now leaves it to.
        let key = create_space(&driver, "Made While Waiting").await?;

        // The space exists and is remote-less: nothing was wired, so
        // nothing can fail against the service.
        let info = get_json(&driver, &format!("/api/repository/{key}")).await?;
        let info = successful_body("read the space configuration", &info);
        // `RepositoryInfo::remote` skips serializing an empty map, so
        // "no remotes" is an ABSENT key rather than an empty object.
        assert!(
            info["remote"]
                .as_object()
                .is_none_or(serde_json::Map::is_empty),
            "a space created before activation must wire no remote, got {}",
            info["remote"],
        );
        let upstream = &info["branch"]["main"]["upstream"];
        assert!(
            upstream.is_null(),
            "main must track nothing before activation, got {upstream}",
        );

        driver.quit().await?;
        Ok(())
    }

    /// An enrolled account stays an account everywhere while its email is
    /// still unconfirmed.
    ///
    /// Copy a share link from the FABB, on an account that can mint one.
    ///
    /// The one path nothing covered. Every other share test here reaches a
    /// link through the registration ceremony's own "copy share link"
    /// button, or asserts the bar's row LABEL without picking it — so the
    /// bar could offer `copy link`, take the click, and do nothing, with
    /// the whole suite green. It did: the bar stamped `<tonk-share>` with
    /// its space once, before the route had resolved one, and never again,
    /// leaving the control bound to nothing for the life of the page.
    ///
    /// The order of the assertions is the point. First the action has to
    /// ANSWER — leave `idle` — because that is the half a control bound to
    /// no space skips; only then is it worth asking whether a link came
    /// back.
    #[dialog_common::test]
    async fn it_copies_a_share_link_from_the_bar(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, "barsharer@example.com").await?;

        // Waiting for the remote: a space with none refuses to mint, and
        // this test is about the control, not about that refusal.
        let key = create_space_awaiting_remote(&driver, "Shared From The Bar", true).await?;
        await_url_containing(&driver, &format!("/space/{key}")).await?;

        // An active account offers the copy action without an account gate.
        open_space_actions(&driver).await?;
        await_share_action(&driver, "link").await?;

        watch_guest_clipboard(&driver).await?;
        click_share_action(&driver, "link").await?;

        let state = await_share_action_working(&driver).await?;
        assert!(
            matches!(state.as_str(), "copying" | "copied" | "failed"),
            "the action must report what the click did, got {state:?}",
        );

        // What the person ends up holding. Asserted on the text the control
        // handed the clipboard rather than on the invite row, because the row
        // is evicted the moment a copy succeeds — the url carries a
        // membership seed in its fragment and is not left sitting in a
        // subscribable overlay — so reading it back would race that eviction
        // on exactly the runs that went best.
        let invite = guest_copied_text(&driver).await?;
        let (address, seed) = invite
            .split_once('#')
            .ok_or_else(|| anyhow!("an invite carries its seed in a fragment, got {invite:?}"))?;
        // A ticket link: the space's own address. The delegation stays in
        // the space as the key's ticket, so none rides in the URL.
        assert!(
            address.contains(&format!("/space/{key}")) && !address.contains("access="),
            "the copied link must be a ticket link into the space, got {address:?}",
        );
        assert!(
            !seed.is_empty(),
            "the copied link must carry a membership seed, got {invite:?}",
        );

        driver.quit().await?;
        Ok(())
    }

    /// A space's open hub row lists its links the way desktop does: `new
    /// link` makes an open link and hands it to the clipboard, the
    /// designated link is the default and resets in place (a new one, then the old
    /// one revoked), and any other link is removed. Each change leaves a
    /// receipt in the spaces line.
    #[dialog_common::test]
    async fn it_makes_resets_and_removes_a_spaces_links_from_its_hub_row(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, "linker@example.com").await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        let before = space_keys(&driver).await?;
        watch_guest_clipboard(&driver).await?;
        enter_hub(&driver).await?;
        open_hub_create(&driver).await?;
        let form = "space-create[data-inline] form";
        wait_for_displayed(&driver, &format!("{form} input[name=name]"))
            .await?
            .send_keys("Linked Space")
            .await?;
        click(&driver, &format!("{form} [data-space-create-submit]")).await?;
        driver.enter_default_frame().await?;
        let key = await_new_space(&driver, &before).await?;
        enter_hub(&driver).await?;
        let row = format!(".space-card[data-space-subject='{key}']");
        wait_for_displayed(&driver, &format!("{row} .hub-link [data-link-ask='reset']")).await?;
        let first = guest_copied_text(&driver).await?;
        enter_guest(&driver).await?;
        assert!(
            first.contains(&format!("/space/{key}")) && first.contains('#'),
            "new link must hand the clipboard a ticket link into the space, got {first:?}",
        );
        wait_for_text_containing(&driver, "[data-hub-receipt]", "made Linked Space").await?;
        wait_for_displayed(&driver, &format!("{row} .hub-link [data-link-copy]")).await?;

        // A second open link is not the default: it is removed, not reset.
        click(&driver, &format!("{row} space-links [data-link-new]")).await?;
        click(&driver, &format!("{row} space-links [data-link-submit]")).await?;
        wait_for_displayed(
            &driver,
            &format!("{row} .hub-link [data-link-ask='remove']"),
        )
        .await?;
        click(
            &driver,
            &format!("{row} .hub-link [data-link-ask='remove']"),
        )
        .await?;
        wait_for_displayed(&driver, &format!("{row} .hub-ask [data-link-keep]")).await?;
        click(&driver, &format!("{row} .hub-ask [data-link-do]")).await?;
        // Each poll re-enters the guest: if the hub reloads under the
        // removal, the frame WebDriver held is gone. A reload also drops the
        // clipboard hook, which says it happened.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            enter_guest(&driver).await?;
            let state = driver
                .execute(
                    "const row = document.querySelector(arguments[1]); \
                     return { receipt: document.querySelector('[data-hub-receipt]')?.textContent ?? null, \
                       links: !!document.querySelector(arguments[0]), \
                       error: document.querySelector(arguments[0] + ' [data-links-err]')?.textContent ?? null, \
                       reloaded: window.__tonkWrote === undefined, \
                       allLinks: document.querySelectorAll('space-links').length, \
                       rows: [...document.querySelectorAll('.hub-row')].map((each) => (each.dataset.spaceSubject ?? '').slice(-6) + (each.hasAttribute('data-open') ? '+open' : '')), \
                       fold: row?.querySelector('.hub-fold')?.outerHTML.slice(0, 1500) ?? null, \
                       oldAddress: document.querySelectorAll('[data-space-address]').length, \
                       sawLinksOnce: window.__sawLinks === true };",
                    vec![
                        serde_json::json!(format!("{row} space-links")),
                        serde_json::json!(row),
                    ],
                )
                .await?
                .json()
                .clone();
            if state["receipt"]
                .as_str()
                .is_some_and(|text| text.contains("removed a passlink from"))
            {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                driver.enter_default_frame().await?;
                let invites = get_json(&driver, &format!("/api/repository/{key}/invites")).await?;
                return Err(anyhow!(
                    "no removal receipt: guest={state} invites={invites}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        // Resetting the default hands over a new link.
        enter_guest(&driver).await?;
        driver
            .execute(r##"window.__tonkWrote = "";"##, Vec::new())
            .await?;
        click(&driver, &format!("{row} .hub-link [data-link-ask='reset']")).await?;
        click(&driver, &format!("{row} .hub-ask [data-link-do]")).await?;
        wait_for_text_containing(
            &driver,
            "[data-hub-receipt]",
            "reset the default passlink of",
        )
        .await?;
        let second = guest_copied_text(&driver).await?;
        assert!(
            second.contains(&format!("/space/{key}")) && second != first,
            "reset must hand over a new link, got {second:?} after {first:?}",
        );

        driver.quit().await?;
        Ok(())
    }

    /// The account customer row has no provider until activation. The FABB
    /// used to require that optional field in its query, so this exact state
    /// resolved as no account: the space offered the account gate and raised the
    /// signup ceremony even though the account already existed.
    #[dialog_common::test]
    async fn it_names_pending_activation_consistently_in_a_space(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        let email = "pending-space@example.com";
        enroll_only(&driver, &env, email).await?;
        dismiss_register_dialog(&driver).await?;
        let customer = get_json(&driver, "/api/customer").await?;
        assert_eq!(
            successful_body("read the customer state", &customer)["status"],
            "Registered",
            "the account waits on email confirmation"
        );

        let key = create_space(&driver, "Waiting for Email").await?;
        await_url_containing(&driver, &format!("/space/{key}")).await?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            enter_guest(&driver).await?;
            let condition = driver
                .execute(
                    r#"const action = document.querySelector('tonk-fab')?.shadowRoot?.querySelector('.condition');
                       return { hidden: action?.hasAttribute('hidden'), text: action?.textContent?.trim() };"#,
                    vec![],
                )
                .await?;
            if condition.json()["hidden"] == false
                && condition.json()["text"] == "confirm your email"
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the FAB must name the existing account's pending step: {}",
                condition.json(),
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        driver.enter_default_frame().await?;

        open_space_actions(&driver).await?;
        await_share_action(&driver, "link").await?;
        enter_guest(&driver).await?;
        let share_copy = driver
            .execute(
                r#"const bar = document.querySelector('tonk-fab');
                   const root = bar?.shadowRoot;
                   return {
                     accountHidden: root?.querySelector('.login')?.hasAttribute('hidden'),
                     link: (root?.querySelector('.share span')?.textContent || '').trim()
                   };"#,
                Vec::new(),
            )
            .await?;
        assert_eq!(
            share_copy.json()["accountHidden"],
            true,
            "a pending account must not offer login or signup: {}",
            share_copy.json(),
        );
        assert!(
            share_copy.json()["link"]
                .as_str()
                .is_some_and(|text| text.contains("copy share link")),
            "the ready share action must remain available: {}",
            share_copy.json(),
        );

        driver.quit().await?;
        Ok(())
    }

    /// Activation records the provider, and a space created after it
    /// attaches to that provider without the page naming one.
    ///
    /// The service decides which provider serves its customers and says
    /// so in the activation receipt; the client records it as a fact on
    /// profile main. Every attach path reads that one answer, so the
    /// page no longer derives `https://{origin}/ucan/` for itself.
    #[dialog_common::test]
    async fn it_attaches_the_recorded_provider_after_activation(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, "provided@example.com").await?;
        let customer = get_json(&driver, "/api/customer").await?;
        assert_eq!(
            successful_body("read the customer state", &customer)["status"],
            "Active"
        );

        // Again no remote: if the worker did not read the recorded
        // provider, this space would come up local-only.
        let key = create_space(&driver, "Made After Activation").await?;

        // The handler creates the space, navigates the client, and
        // attaches the remote AFTER — deliberately, so the navigation
        // does not wait on the network. The space existing is therefore
        // not the attach having landed, so poll rather than read once.
        await_subscription(
            &driver,
            "/api/repository/profile:tonk/branch/main/query",
            tonk_worker::helpers::remote_concept_wire_query(),
            &format!(
                r#"const rows = frame.conclusions || frame.asserted || [];
                   return rows.some((row) => JSON.stringify(row).includes({key:?}));"#
            ),
            30_000,
        )
        .await
        .context("an activated account's space must wire the origin remote")?;
        let info = get_json(&driver, &format!("/api/repository/{key}")).await?;
        let info = successful_body("read the space configuration", &info);
        assert!(
            info["remote"]["origin"].is_object(),
            "the attached remote must be `origin`, got {}",
            info["remote"],
        );
        let upstream = &info["branch"]["main"]["upstream"];
        assert_eq!(
            upstream["remote"].as_str(),
            Some("origin"),
            "main must track the attached remote, got {upstream}",
        );

        driver.quit().await?;
        Ok(())
    }

    /// A space created before activation becomes syncable once the account
    /// has fully reconciled, and not before.
    ///
    /// Creation still withholds the remote while the service would refuse
    /// provisioning. Once activation is observed and the account pull has
    /// converged, the worker scans local replicas, provisions every one with
    /// zero remotes, and attaches the account provider without another user
    /// action.
    #[dialog_common::test]
    async fn it_syncs_a_local_only_space_once_the_account_reconciles(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        let email = "optin@example.com";
        enroll_only(&driver, &env, email).await?;
        dismiss_register_dialog(&driver).await?;
        let customer = get_json(&driver, "/api/customer").await?;
        assert_eq!(
            successful_body("read the customer state", &customer)["status"],
            "Registered",
            "activation is pending until the emailed link is opened"
        );

        let key = create_space(&driver, "Opted In").await?;

        // Creating a space navigates into it — the handler posts a
        // navigate effect to the originating client — so come back to
        // the Hub before confirming the email.
        driver.goto(env.tonk_web.as_str()).await?;

        // Confirm the email, so a provider exists to attach to.
        activate(&driver, &env, email).await?;
        let customer = get_json(&driver, "/api/customer").await?;
        assert_eq!(
            successful_body("read the customer state", &customer)["status"],
            "Active"
        );

        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let info = get_json(&driver, &format!("/api/repository/{key}")).await?;
            let info = successful_body("read the space configuration", &info);
            if info["remote"]["origin"].is_object()
                && info["branch"]["main"]["upstream"]["remote"].as_str() == Some("origin")
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "account reconciliation did not attach origin/main: {info}",
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let pushed = post_json(
                &driver,
                &format!("/api/repository/{key}/branch/main/sync/push"),
                serde_json::json!({}),
            )
            .await?;
            if pushed["status"]
                .as_u64()
                .is_some_and(|status| (200..300).contains(&status))
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "an opted-in space must be provisioned and pushable: {pushed}"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        driver.quit().await?;
        Ok(())
    }

    /// Each browser opens its own account envelope. Repeated copies in that
    /// document reuse the one recovered URL and never mint a replacement.
    #[dialog_common::test]
    async fn it_recovers_the_same_passlink_after_reload_and_on_a_second_device(
        env: TestEnvironment,
    ) -> Result<()> {
        let (first, authenticator) = driver_with_prf_authenticator(&env).await?;
        sign_up(&first, &env, "issuer@example.com").await?;
        let space = create_space_awaiting_remote(&first, "Passlink recovery", true).await?;
        let base = format!("/api/repository/{space}");
        let minted = post_json(&first, &format!("{base}/invite"), serde_json::json!({})).await?;
        let invite = successful_body("mint open passlink", &minted);
        let target = invite["targetCid"].as_str().context("missing target")?;
        let original = invite["url"].as_str().context("missing URL")?;
        goto(&first, env.tonk_web.as_str()).await?;
        first.refresh().await?;
        wait_for_service_worker(&first).await?;

        let (second, _) = second_device_with_same_passkey(&env, &first, &authenticator).await?;
        wait_for_service_worker(&second).await?;
        raise_cluster_from_hub(&second, &env).await?;
        run_cluster_login(&second, "issuer@example.com").await?;
        second.enter_default_frame().await?;

        for browser in [&first, &second] {
            let path = format!("{base}/invites/{target}/copy");
            let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
            loop {
                let saved = get_json(browser, &path).await?;
                if saved["status"].as_u64() == Some(200) {
                    break;
                }
                anyhow::ensure!(
                    tokio::time::Instant::now() < deadline,
                    "account backup never arrived: {}",
                    saved["status"]
                );
                for client in [&first, browser] {
                    let _ = post_json(client, "/api/sync", serde_json::json!({})).await;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            goto(browser, env.tonk_web.as_str()).await?;
            wait_for_service_worker(browser).await?;
            watch_clipboard(browser).await?;
            browser.execute("window.unlocks=0; const recover=window.tonkIdentity.recoverPasslink; window.tonkIdentity.recoverPasslink=(record)=>{window.unlocks++;return recover(record)};",Vec::new()).await?;
            enter_hub(browser).await?;
            let card = format!(".space-card[data-space-subject='{space}']");
            click(browser, &format!("{card} .hub-toggle")).await?;
            for _ in 0..2 {
                click(browser, &format!("{card} [data-link-copy='{target}']")).await?;
                browser.enter_default_frame().await?;
                anyhow::ensure!(
                    copied_text(browser).await? == original,
                    "the copied passlink changed"
                );
                browser
                    .execute("window.__tonkCopied='';", Vec::new())
                    .await?;
                enter_guest(browser).await?;
            }
            browser.enter_default_frame().await?;
            assert_eq!(
                browser
                    .execute("return window.unlocks", Vec::new())
                    .await?
                    .json()
                    .as_u64(),
                Some(1)
            );
        }
        first.quit().await?;
        second.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_backs_up_a_claimed_space_for_another_account_device(
        env: TestEnvironment,
    ) -> Result<()> {
        let creator = driver_with_prf(&env).await?;
        sign_up(&creator, &env, "creator@example.com").await?;

        let key = create_space_awaiting_remote(&creator, "Shared Garden", true).await?;
        let pushed = post_json(
            &creator,
            &format!("/api/repository/{key}/branch/main/sync/push"),
            serde_json::json!({}),
        )
        .await?;
        successful_body("push synced space", &pushed);

        let invited = post_json(
            &creator,
            &format!("/api/repository/{key}/invite"),
            serde_json::json!({ "baseUrl": env.tonk_web.join("join")? }),
        )
        .await?;
        let invite_url = successful_body("mint invite", &invited)["url"]
            .as_str()
            .context("invite response omitted its URL")?
            .to_string();
        creator.quit().await?;

        let (claimer, authenticator) = driver_with_prf_authenticator(&env).await?;
        sign_up(&claimer, &env, "claimer@example.com").await?;
        let visited = post_json(
            &claimer,
            "/api/profile/join",
            serde_json::json!({ "url": invite_url }),
        )
        .await?;
        successful_body("join shared space", &visited);

        // A sync poke schedules work; it is not a publication barrier. Keep
        // the source browser alive until an independent device has recovered
        // the account directory, exactly as a second-device sign-in does.
        let (recovered, _) =
            second_device_with_same_passkey(&env, &claimer, &authenticator).await?;
        wait_for_service_worker(&recovered).await?;
        raise_cluster_from_hub(&recovered, &env).await?;
        run_cluster_login(&recovered, "claimer@example.com").await?;
        // The trigger wearing the account's name is the sign-in; the
        // address is a fact this second device only holds once the
        // account has synced, so it is not what proves the link.
        let signed_in = async {
            enter_hub(&recovered).await?;
            wait_for_text_without(&recovered, "[data-account-trigger]", "add an account").await?;
            recovered.enter_default_frame().await?;
            Ok::<(), anyhow::Error>(())
        };
        if let Err(wait_error) = signed_in.await {
            recovered.enter_default_frame().await?;
            let status = get_json(&recovered, "/api/account").await?;
            return Err(wait_error).context(format!(
                "second-device sign-in never showed the account: {status}"
            ));
        }

        // Sign-in success precedes the account content pull that
        // carries the directory rows, and the on-demand mount needs
        // those rows. The Hub renders from a live subscription, so
        // arrival is eventually consistent by design; poll the load
        // the same way a page would re-render.
        let mut restored = get_json(&recovered, &format!("/api/repository/{key}")).await?;
        for _ in 0..30 {
            if restored["status"].as_u64().is_some_and(|s| s == 200) {
                break;
            }
            let _ = post_json(&claimer, "/api/sync", serde_json::json!({})).await;
            let _ = post_json(&recovered, "/api/sync", serde_json::json!({})).await;
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            restored = get_json(&recovered, &format!("/api/repository/{key}")).await?;
        }
        let restored = successful_body("load claimed space on second device", &restored);
        assert_eq!(restored["subject"], key);
        claimer.quit().await?;

        let pulled = post_json(
            &recovered,
            &format!("/api/repository/{key}/branch/main/sync/pull"),
            serde_json::json!({}),
        )
        .await?;
        successful_body("pull claimed space on second device", &pulled);
        let hydrated = get_json(&recovered, &format!("/api/repository/{key}")).await?;
        assert_eq!(
            successful_body("load pulled space on second device", &hydrated)["label"],
            "Shared Garden"
        );

        recovered.quit().await?;
        Ok(())
    }

    /// The full deletion stack under the button, the way a person runs
    /// it: the reviewed dialog on the Hub's settings page, the typed
    /// address, the acknowledgement, the passkey the worker asks for
    /// through the consent card, and one purge presented to the service.
    #[dialog_common::test]
    async fn it_deletes_the_account_and_releases_its_email_and_profile(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        let email = "goner@example.com";
        sign_up(&driver, &env, email).await?;

        let key = create_space_awaiting_remote(&driver, "Doomed Garden", true).await?;
        let pushed = post_json(
            &driver,
            &format!("/api/repository/{key}/branch/main/sync/push"),
            serde_json::json!({}),
        )
        .await?;
        successful_body("push synced space", &pushed);

        // Wait for the created space's provider record before reviewing deletion.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let reply = get_json(&driver, "/api/account/deletion/plan").await?;
            let plan = successful_body("review the deletion plan", &reply);
            assert_eq!(plan["email"], email, "plan reveals the verified email");
            if plan["spaces"].as_array().map(Vec::len) == Some(1) {
                assert_eq!(plan["joinedSpaces"], 0);
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "Doomed Garden must be hosted before deletion: {plan}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // Creating a space navigates the page into it, so go back to
        // where the deletion controls live.
        open_hub_settings(&driver, &env).await?;
        click(&driver, "[data-delete-account-open]").await?;
        wait_for_text_containing(&driver, "[data-delete-scope]", "the 1 space you own").await?;

        // It asks first, in place: the question opens with focus on the
        // safe answer, and keeping the account closes it again.
        wait_for_displayed(&driver, "[data-delete-ask] [data-ask-keep]").await?;
        click(&driver, "[data-delete-ask] [data-ask-keep]").await?;
        wait_for_displayed(&driver, "[data-delete-account-open]").await?;
        click(&driver, "[data-delete-account-open]").await?;
        wait_for_displayed(&driver, "[data-delete-ask] [data-delete-account-submit]").await?;

        // The passkey is asked for on this click, with no card between.
        click(&driver, "[data-delete-account-submit]").await?;

        // The purge retires this profile and rotates onto a fresh one;
        // the top page leaves for the Hub, which offers to add an
        // account again.
        if let Err(error) = await_url_path(&driver, "/").await {
            let consent = custody_consent_diagnostic(&driver).await;
            return Err(error).context(format!("deletion consent={consent}"));
        }
        enter_hub(&driver).await?;
        wait_for_text_containing(&driver, "[data-account-trigger]", "add an account").await?;
        driver.enter_default_frame().await?;

        // The profile is unlinked: the deletion plan is no longer
        // reviewable because there is no account to review.
        let after = get_json(&driver, "/api/account/deletion/plan").await?;
        assert_eq!(
            after["status"], 404,
            "a deleted account leaves nothing to plan against: {after}"
        );
        // The retired profile held no joined spaces, so it was forgotten
        // rather than left behind as a ghost local workspace.
        let profiles = get_json(&driver, "/api/profiles").await?;
        assert_eq!(
            successful_body("list profiles after deletion", &profiles)["profiles"]
                .as_array()
                .map(Vec::len),
            Some(1),
            "only the fresh profile remains: {profiles}"
        );

        // The released email creates a genuinely new account on the
        // fresh profile.
        sign_up(&driver, &env, email).await?;
        let recreated = account_summary(&driver).await?;
        assert_eq!(
            successful_body("load the recreated account", &recreated)["email"],
            email
        );

        driver.quit().await?;
        Ok(())
    }

    /// A tab left open on another account reloads itself when the
    /// profile switches under it.
    ///
    /// The worker binds each client to the active-profile generation
    /// and answers a stale client's profile-scoped requests with `409
    /// profile changed; reload required`, so the old tab cannot ACT on
    /// the account it is showing. Without a reload it goes on
    /// DISPLAYING it, which is the worse state: a page that looks
    /// signed in as someone it can no longer be.
    ///
    /// The reload comes from `tonk_host::navigate`, which listens for
    /// the worker's `profile-changed` broadcast and reloads the TOP
    /// page — the guest that may have asked for the switch is an
    /// opaque document whose own reload would fix nothing. That path
    /// had unit coverage but nothing end to end, so a change to the
    /// broadcast, the listener, or the message shape could break every
    /// open tab and no test would notice.
    ///
    /// Proven by a marker planted on the document: a reload discards
    /// it. Asserting on rendered account text instead would pass for
    /// the wrong reason, since a tab that merely re-rendered would
    /// satisfy it too.
    #[dialog_common::test]
    async fn it_reloads_a_tab_whose_profile_switched_in_another_tab(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, "watcher@example.com").await?;

        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        driver.enter_default_frame().await?;
        let observer = driver.window().await?;

        // Plant the marker. It lives on `window`, so only a genuine
        // document reload clears it.
        driver
            .execute("window.__tonkReloadProbe = 'original';", Vec::new())
            .await?;

        // A second tab switches the profile out from under the first.
        let switcher = driver.new_tab().await?;
        driver.switch_to_window(switcher).await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        let added = post_json(&driver, "/api/profiles/add", serde_json::json!({})).await?;
        successful_body("add test profile", &added);
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        click(&driver, "[data-account-trigger]").await?;
        driver.enter_default_frame().await?;
        await_register_dialog(&driver).await?;

        // Back to the observer: its marker must be gone.
        driver.switch_to_window(observer).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let probe = driver
                .execute("return window.__tonkReloadProbe ?? null;", Vec::new())
                .await
                .ok()
                .map(|ret| ret.json().clone());
            let stale = matches!(
                probe.as_ref().and_then(|value| value.as_str()),
                Some("original")
            );
            if !stale {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!(
                    "the tab kept its pre-switch document; it never reloaded on `profile-changed`"
                ));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_adds_a_second_account_and_switches_between_disjoint_space_lists(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, "first@example.com").await?;

        // First account creates a space; its Hub lists it.
        let key = create_space_awaiting_remote(&driver, "First Garden", true).await?;
        let listed = get_json(&driver, "/api/profile").await?;
        let space_keys = |body: &serde_json::Value| -> Vec<String> {
            body["space"]
                .as_array()
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|entry| entry["key"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        assert!(space_keys(successful_body("list first account's spaces", &listed)).contains(&key));
        let profiles = get_json(&driver, "/api/profiles").await?;
        let profiles_before_add = successful_body("list profiles", &profiles);
        let profile_count_before_add = profiles_before_add["profiles"]
            .as_array()
            .context("profile roster is not an array")?
            .len();
        let (first_profile, _) = active_profile_and_label(profiles_before_add)?;

        // The real Hub frame renders the first account's space.
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        wait_for_text_containing(&driver, ".hub-rows", "First Garden").await?;
        driver.enter_default_frame().await?;

        // Prepare a fresh profile through the API, then use the unlinked
        // Hub's account action. Settings no longer exposes account switching.
        let added = post_json(&driver, "/api/profiles/add", serde_json::json!({})).await?;
        successful_body("add test profile", &added);
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        click(&driver, "[data-account-trigger]").await?;
        driver.enter_default_frame().await?;
        await_register_dialog(&driver).await?;
        let profiles = get_json(&driver, "/api/profiles").await?;
        let before_submit = successful_body("list profiles before add submit", &profiles);
        assert_eq!(
            before_submit["profiles"]
                .as_array()
                .context("profile roster is not an array")?
                .len(),
            profile_count_before_add + 1,
            "Add account lands on a fresh profile"
        );
        assert_ne!(
            active_profile_and_label(before_submit)?.0,
            first_profile,
            "Add account switches onto the fresh profile"
        );

        run_cluster_ceremony(&driver, "second@example.com").await?;
        activate(&driver, &env, "second@example.com").await?;

        // The second account sees none of the first account's spaces.
        let listed = get_json(&driver, "/api/profile").await?;
        assert!(
            space_keys(successful_body("list second account's spaces", &listed)).is_empty(),
            "a fresh account must not see the other account's spaces"
        );
        let summary = account_summary(&driver).await?;
        let passkey_created_on =
            successful_body("read second account summary", &summary)["passkey"]["createdOn"]
                .as_str()
                .context("second account summary omitted passkey creation device")?
                .to_string();

        // The second account's sealed Hub has its own empty roster.
        // Signup chose this name. The profile roster can still contain its
        // generated name until account-state convergence projects the choice.
        // Do not save that transient label as the Hub's expected account name.
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        if let Err(error) =
            wait_for_text_containing(&driver, "[data-account-trigger]", "Tab Owner").await
        {
            let diagnostic = driver
                .execute(
                    r#"return {
                        trigger: document.querySelector('[data-account-trigger]')?.textContent,
                        error: document.querySelector('[data-account-error]')?.textContent,
                        errorHidden: document.querySelector('[data-account-error]')?.hidden,
                        tab: document.querySelector('hub-bar')?.getAttribute('path'),
                        linking: document.querySelector('hub-bar')?.getAttribute('linking'),
                        barRegistered: !!customElements.get('hub-bar'),
                        hasTonkFetch: typeof window.tonk?.fetch === 'function'
                    }"#,
                    Vec::new(),
                )
                .await
                .map(|value| value.json().to_string())
                .unwrap_or_else(|diagnostic_error| {
                    format!("unable to inspect Hub state: {diagnostic_error}")
                });
            return Err(error).context(format!("Hub account diagnostic: {diagnostic}"));
        }
        wait_for_displayed(&driver, "[data-spaces-sheet] [data-new-space]").await?;
        let create_action = element(&driver, "[data-spaces-sheet] [data-new-space]")
            .await?
            .text()
            .await?;
        assert!(
            create_action.contains("new space"),
            "an empty Hub roster must show the creation action: {create_action:?}"
        );
        assert!(
            driver.find_all(By::Css(".hub-row")).await?.is_empty(),
            "an empty Hub roster must not render a space row"
        );
        let second_stack = element(&driver, ".hub-rows").await?.text().await?;
        assert!(
            !second_stack.contains("First Garden"),
            "the second account's Hub must omit the first account's space"
        );

        // The sealed Hub's settings row is a link to the /settings route:
        // the same chrome with the account settings section open and
        // unsupported Devices/Usage/Syncing surfaces absent.
        click(&driver, "[data-account-trigger]").await?;
        await_url_path(&driver, "/settings").await?;
        driver.enter_default_frame().await?;
        enter_hub(&driver).await?;
        element(&driver, "account-settings").await?;
        wait_for_text(&driver, "[data-settings-email]", "second@example.com").await?;
        wait_for_text(
            &driver,
            "[data-settings-passkey-device]",
            passkey_created_on.as_str(),
        )
        .await?;
        assert!(
            driver
                .find_all(By::Css("account-settings [data-pane=\"devices\"]"))
                .await?
                .is_empty(),
            "settings must not expose a devices tab or pane"
        );
        let settings_text = element(&driver, "account-settings")
            .await?
            .text()
            .await?
            .to_ascii_lowercase();
        for forbidden in ["usage", "upgrade", "metering", "syncing"] {
            assert!(
                !settings_text.contains(forbidden),
                "settings must not contain {forbidden}"
            );
        }

        // The authoritative display-name write repaints the bar's account
        // cell and remains in the field after the page is reloaded.
        let display_name = element(&driver, "[data-settings-name]").await?;
        let select_all = if cfg!(target_os = "macos") {
            Key::Command + "a"
        } else {
            Key::Control + "a"
        };
        display_name.send_keys(select_all).await?;
        display_name.send_keys("Second Hub").await?;
        display_name.send_keys(Key::Enter).await?;
        // Settings hides the header. Observe the fact-backed label's DOM
        // content here; WebDriver's visible text is intentionally empty.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let label = driver.execute(
                "return document.querySelector('[data-account-trigger] [data-account-name]')?.textContent?.trim() || '';",
                vec![],
            ).await?;
            if label.json() == "Second Hub" {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the renamed account did not reach the header: {}",
                label.json()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        driver.enter_default_frame().await?;
        let settings = driver.current_url().await?;
        goto(&driver, settings.as_str()).await?;
        enter_hub(&driver).await?;
        wait_for_value(&driver, "[data-settings-name]", "Second Hub").await?;
        driver.enter_default_frame().await?;

        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        wait_for_text(&driver, "[data-account-label]", "Second Hub").await?;

        // Profile switching remains an API capability, without a settings roster.
        let switched = post_json(
            &driver,
            "/api/profiles/activate",
            serde_json::json!({ "profile": first_profile }),
        )
        .await?;
        successful_body("restore first test profile", &switched);
        goto(&driver, &format!("{}settings", env.tonk_web)).await?;
        // The switch was made from the account page and the reload lands
        // there, where the stack is not shown; the spaces tab is the way
        // back to it, pushed in place.
        enter_hub(&driver).await?;
        click(&driver, "[data-account-close]").await?;
        wait_for_text_containing(&driver, ".hub-rows", "First Garden").await?;
        driver.enter_default_frame().await?;
        let listed = get_json(&driver, "/api/profile").await?;
        assert!(
            space_keys(successful_body("relist first account's spaces", &listed)).contains(&key),
            "switching back must restore the first account's space list"
        );
        enter_hub(&driver).await?;
        click(&driver, "[data-account-trigger]").await?;
        wait_for_displayed(&driver, "[data-sign-out-open]").await?;
        assert!(driver.find_all(By::Css(".switch-panel")).await?.is_empty());

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_signs_into_another_account_without_rebinding_retained_local_spaces(
        env: TestEnvironment,
    ) -> Result<()> {
        const FIRST: &str = "retained-first@example.com";
        const SECOND: &str = "retained-second@example.com";

        let (driver, authenticator) = driver_with_prf_authenticator(&env).await?;
        sign_up(&driver, &env, FIRST).await?;
        let first_credential = credential_ids(&driver, &authenticator)
            .await?
            .into_iter()
            .next()
            .context("the first signup minted no passkey")?;
        let profiles = get_json(&driver, "/api/profiles").await?;
        let profiles = successful_body("profiles after first signup", &profiles);
        let first_profile = profiles["active"]
            .as_str()
            .context("the first profile has no active handle")?
            .to_string();

        let added = post_json(&driver, "/api/profiles/add", serde_json::json!({})).await?;
        successful_body("add test profile", &added);
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        click(&driver, "[data-account-trigger]").await?;
        driver.enter_default_frame().await?;
        run_cluster_ceremony(&driver, SECOND).await?;
        activate(&driver, &env, SECOND).await?;
        let profiles = get_json(&driver, "/api/profiles").await?;
        let profiles = successful_body("profiles after second signup", &profiles);
        let second_profile = profiles["active"]
            .as_str()
            .context("the second profile has no active handle")?
            .to_string();
        let profile_count = profiles["profiles"]
            .as_array()
            .context("profile roster is not an array")?
            .len();
        assert_ne!(first_profile, second_profile);

        let switched = post_json(
            &driver,
            "/api/profiles/activate",
            serde_json::json!({ "profile": first_profile.clone() }),
        )
        .await?;
        successful_body("switch back to first profile", &switched);
        goto(&driver, env.tonk_web.as_str()).await?;
        open_hub_settings(&driver, &env).await?;
        click(&driver, "[data-sign-out-open]").await?;
        driver.enter_default_frame().await?;
        let before_sign_out = driver
            .execute("return performance.timeOrigin", Vec::new())
            .await?
            .json()
            .clone();
        enter_hub(&driver).await?;
        click(&driver, "[data-sign-out-submit]").await?;
        wait_for_top_reload(&driver, &before_sign_out, "sign-out").await?;

        // Signing out lands on a branch that follows no account, minted
        // for it: the other account is not switched onto, since nothing
        // on it was asked for, but it stays listed for the switcher.
        let profiles = get_json(&driver, "/api/profiles").await?;
        let profiles = successful_body("profiles after first sign-out", &profiles);
        let landing = profiles["active"]
            .as_str()
            .context("profiles omitted the active profile")?
            .to_owned();
        assert_ne!(
            landing, first_profile,
            "sign-out leaves the account's branch"
        );
        assert_ne!(
            landing, second_profile,
            "sign-out does not switch onto another account unasked"
        );
        let signed_out_count = profiles["profiles"]
            .as_array()
            .context("profile roster is not an array")?
            .len();
        assert_eq!(
            signed_out_count,
            profile_count + 1,
            "sign-out lands on a branch of its own, beside both accounts'"
        );

        // The signed-out profile remains explicitly reachable for its local
        // work, but is no longer the default Hub landing view.
        let switched = post_json(
            &driver,
            "/api/profiles/activate",
            serde_json::json!({ "profile": first_profile.clone() }),
        )
        .await?;
        successful_body("open signed-out first profile", &switched);
        goto(&driver, env.tonk_web.as_str()).await?;

        let retained = create_space_awaiting_remote(&driver, "Retained Draft", false).await?;
        let repository = get_json(&driver, &format!("/api/repository/{retained}")).await?;
        assert!(
            successful_body("retained local space", &repository)["remote"]
                .as_object()
                .is_none_or(serde_json::Map::is_empty),
            "a space created after sign-out must stay local-only"
        );

        remove_credential(&driver, &authenticator, &first_credential).await?;

        // Bind a sibling top-level document to A's current generation. It
        // must be reloaded by the worker before it can observe B.
        let ceremony_tab = driver.window().await?;
        let sibling_tab = driver.new_tab().await?;
        driver.switch_to_window(sibling_tab.clone()).await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        wait_for_service_worker(&driver).await?;
        let _ = get_json(&driver, "/api/profile").await?;
        let sibling_before = driver
            .execute("return performance.timeOrigin", Vec::new())
            .await?
            .json()
            .clone();
        driver.switch_to_window(ceremony_tab.clone()).await?;

        raise_cluster_from_hub(&driver, &env).await?;
        run_cluster_login(&driver, SECOND).await?;

        let profiles = get_json(&driver, "/api/profiles").await?;
        let profiles = successful_body("profiles after routed login", &profiles);
        assert_eq!(profiles["active"], second_profile);
        assert_eq!(
            profiles["profiles"]
                .as_array()
                .context("profile roster is not an array")?
                .len(),
            signed_out_count,
            "routing to an existing account must not create another branch"
        );
        let summary = account_summary(&driver).await?;
        assert_eq!(
            successful_body("second account summary", &summary)["email"],
            SECOND
        );
        assert!(
            !space_keys(&driver).await?.contains(&retained),
            "the second account must not inherit the first profile's retained space"
        );

        driver.switch_to_window(sibling_tab).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            if driver
                .execute("return performance.timeOrigin", Vec::new())
                .await
                .is_ok_and(|current| current.json() != &sibling_before)
            {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!(
                    "the sibling tab did not reload after account profile routing"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        wait_for_service_worker(&driver).await?;
        let sibling_summary = account_summary(&driver).await?;
        assert_eq!(
            successful_body("second account in reloaded sibling", &sibling_summary)["email"],
            SECOND,
            "the sibling may render B only after receiving a new client context"
        );
        driver.switch_to_window(ceremony_tab).await?;

        let switched = post_json(
            &driver,
            "/api/profiles/activate",
            serde_json::json!({ "profile": first_profile.clone() }),
        )
        .await?;
        successful_body("return to signed-out workspace", &switched);
        goto(&driver, env.tonk_web.as_str()).await?;
        assert!(space_keys(&driver).await?.contains(&retained));
        let second_local =
            create_space_awaiting_remote(&driver, "Retained Follow-up", false).await?;
        assert!(space_keys(&driver).await?.contains(&second_local));

        driver.quit().await?;
        Ok(())
    }

    /// ACCT-C14 / HANDOFF-21: app chrome keeps person invitations and tool
    /// connections explicit, and the harness-built CLI accepts only the latter.
    #[cfg(feature = "connection-invites")]
    #[dialog_common::test]
    async fn tool_connection_rejects_person_links_and_confirms_the_cli(
        env: TestEnvironment,
    ) -> Result<()> {
        let browser = driver_with_prf(&env).await?;
        sign_up(&browser, &env, "tool-connection@example.com").await?;
        let key = create_space_awaiting_remote(&browser, "Tool connection", true).await?;
        await_url_containing(&browser, &format!("/space/{key}")).await?;

        // The share action remains an ordinary person invite. Exercise the
        // actual clipboard handoff, then prove the CLI refuses it without
        // producing its registry.
        watch_guest_clipboard(&browser).await?;
        await_share_action(&browser, "link").await?;
        click_share_action(&browser, "link").await?;
        let _ = await_share_action_working(&browser).await?;
        let person_link = guest_copied_text(&browser).await?;
        let profile = tempfile::tempdir()?;
        let rejected = run_cli(
            &env,
            &profile,
            &[
                "join".into(),
                person_link,
                "--name".into(),
                "not-a-tool".into(),
            ],
        )
        .await?;
        anyhow::ensure!(
            !rejected.status.success(),
            "person invite reached CLI import"
        );
        anyhow::ensure!(
            rejected
                .stderr
                .contains("This link invites a person to the space.")
                && rejected.stderr.contains("connect agent"),
            "wrong-kind error was not actionable: {}",
            rejected.stderr
        );
        anyhow::ensure!(
            !profile.path().join("spaces/spaces.json").exists(),
            "rejected person invite created a space registry"
        );

        // Connect agent issues one scoped link. Copying the prompt again
        // must retain that identity rather than minting another grant.
        click_agent_connection_action(&browser).await?;
        await_agent_connection_ready(&browser, &key).await?;
        let tool_link = copy_agent_connection_link(&browser)
            .await
            .context("copy initial tool link")?;
        anyhow::ensure!(
            tool_link.contains("#tonk-agent-v2="),
            "tool action copied a non-scoped link"
        );
        let prompt = copy_agent_connection_prompt(&browser).await?;
        anyhow::ensure!(
            prompt.matches(&tool_link).count() == 1
                && prompt.contains("Agent connection confirmed"),
            "tool prompt did not retain the one scoped link"
        );
        assert_prompt_command(&prompt, &env.tonk_web, &tool_link)?;

        // Publish the source branch before the isolated CLI pulls it.
        let pushed = post_json(
            &browser,
            &format!("/api/repository/{key}/branch/main/sync/push"),
            serde_json::json!({}),
        )
        .await?;
        successful_body("publish tool connection source", &pushed);
        let registry = import_agent_bearer(&env, &profile, &tool_link, "tool-space").await?;
        assert!(
            registry
                .get("account")
                .is_none_or(serde_json::Value::is_null),
            "tool connection created a CLI account"
        );

        // Returning to the same space may recover its session invitation.
        // Copying the displayed prompt must not mint another grant.
        goto(
            &browser,
            env.tonk_web.join(&format!("space/{key}"))?.as_str(),
        )
        .await?;
        wait_for_service_worker(&browser).await?;
        click_agent_connection_action(&browser).await?;
        await_agent_connection_ready(&browser, &key).await?;
        let returning = copy_agent_connection_link(&browser)
            .await
            .context("copy returning tool link")?;
        assert_eq!(
            copy_agent_connection_link(&browser)
                .await
                .context("copy returning tool link again")?,
            returning,
            "copying the returning agent prompt minted another grant"
        );

        // Changing spaces replaces the whole app-owned surface. Its explicit
        // target and copied bearer must both belong to the new space, never to
        // the modal that was open on the previous route.
        let second = create_space_awaiting_remote(&browser, "Second tool space", true).await?;
        await_url_containing(&browser, &format!("/space/{second}")).await?;
        click_agent_connection_action(&browser).await?;
        await_agent_connection_ready(&browser, &second).await?;
        let switched = copy_agent_connection_link(&browser)
            .await
            .context("copy tool link after switching spaces")?;
        anyhow::ensure!(
            switched != returning && switched != tool_link,
            "space switch exposed a stale tool bearer"
        );

        browser.quit().await?;
        Ok(())
    }

    #[cfg(feature = "connection-invites")]
    #[dialog_common::test]
    async fn fabb_connect_agent_receives_a_minted_invitation(env: TestEnvironment) -> Result<()> {
        let browser = driver_with_prf(&env).await?;
        sign_up(&browser, &env, "fabb-agent@example.com").await?;
        let key = create_space_awaiting_remote(&browser, "FAB agent", true).await?;
        await_url_containing(&browser, &format!("/space/{key}")).await?;
        enter_guest(&browser).await?;
        let open_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let opened = browser
                .execute(
                    r#"const bar = document.querySelector('tonk-fab');
                       const agent = bar?.querySelector('tonk-agent-panel');
                       const barClass = customElements.get('tonk-fab');
                       const agentClass = customElements.get('tonk-agent-panel');
                       const root = bar?.shadowRoot;
                       if (!barClass || !agentClass || !(bar instanceof barClass) ||
                           !(agent instanceof agentClass) ||
                           typeof agent.__tonkReset !== 'function' ||
                           bar.hasAttribute('data-account-required') ||
                           agent.getAttribute('space') !== arguments[0] ||
                           !root?.querySelector('.space') || !root?.querySelector('.agent'))
                         return false;
                       root.querySelector('.space').click();
                       root.querySelector('.agent').click();
                       return !root.querySelector('#agent-panel').hidden;"#,
                    vec![serde_json::json!(key)],
                )
                .await?;
            if opened.json() == true {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < open_deadline,
                "FAB agent panel did not become ready to open"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        loop {
            let state = browser
                .execute(
                    r#"const bar = document.querySelector('tonk-fab');
                       const root = bar?.shadowRoot;
                       return {
                         status: root?.querySelector('.agent-status')?.textContent,
                         copyHidden: root?.querySelector('#agent-panel .panel-copy')?.hidden,
                         retryHidden: root?.querySelector('#agent-panel .agent-retry')?.hidden,
                         agentSpace: bar?.querySelector('tonk-agent-panel')?.getAttribute('space'),
                         accountRequired: bar?.hasAttribute('data-account-required')
                       };"#,
                    Vec::new(),
                )
                .await?;
            if state.json()["copyHidden"] == false {
                break;
            }
            if state.json()["retryHidden"] == false || tokio::time::Instant::now() >= deadline {
                anyhow::bail!(
                    "FAB agent invitation did not become ready: {}",
                    state.json()
                );
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        browser.quit().await?;
        Ok(())
    }

    /// ACCT-C14 / HANDOFF-21: an actual browser-issued bearer works after its issuing browser exits.
    /// The test never imports browser/account signing material into the CLI.
    #[cfg(feature = "connection-invites")]
    #[dialog_common::test]
    // Storybook HANDOFF-21: recover signup into the original scoped invitation.
    async fn it_returns_from_agent_invite_signup_and_connects_the_original_space(
        env: TestEnvironment,
    ) -> Result<()> {
        let browser = driver_with_prf(&env).await?;
        goto(&browser, env.tonk_web.as_str()).await?;
        wait_for_service_worker(&browser).await?;
        let key = create_space_awaiting_remote(&browser, "Before signup", false).await?;
        await_url_containing(&browser, &format!("/space/{key}")).await?;
        let original = browser.current_url().await?;
        enter_guest(&browser).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let opened = browser
                .execute(
                    r#"const bar=document.querySelector('tonk-fab');
                       const root=bar?.shadowRoot;
                       const actions=root?.querySelector('.run');
                       if (!bar?.hasAttribute('data-account-required') || !actions) return false;
                       if (actions.hidden) root.querySelector('.space')?.click();
                       const panel=root.querySelector('#agent-panel');
                       if (panel?.hidden) root.querySelector('.agent')?.click();
                       const gate=root.querySelector('.agent-continue');
                       if (panel?.hidden || !gate) return false;
                       gate.click();
                       return true;"#,
                    vec![],
                )
                .await?;
            if opened.json() == true {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "agent account gate did not open"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        browser.enter_default_frame().await?;
        run_cluster_ceremony(&browser, "agent-recovery@example.com").await?;
        activate_in_another_tab(&browser, &env, "agent-recovery@example.com").await?;
        wait_for_absent(&browser, "#tonk-register").await?;
        assert_eq!(browser.current_url().await?, original);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        loop {
            let info = get_json(&browser, &format!("/api/repository/{key}")).await?;
            let info = successful_body("read recovered space", &info);
            if info["remote"]["origin"].is_object() {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the recovered space never attached a remote: {info}"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let pushed = post_json(
            &browser,
            &format!("/api/repository/{key}/branch/main/sync/push"),
            serde_json::json!({}),
        )
        .await?;
        successful_body("publish recovered space", &pushed);
        click_agent_connection_action(&browser).await?;
        await_agent_connection_ready(&browser, &key).await?;
        let invite = copy_agent_connection_link(&browser)
            .await
            .context("copy recovered invitation")?;
        let profile = tempfile::tempdir()?;
        let output = tonk_command_in(&env, &profile)
            .args(["join", &invite, "--name", "recovered-space"])
            .env("TONK_CONNECTION_ORIGIN", env.tonk_web.as_str())
            .output()
            .await?;
        anyhow::ensure!(
            output.status.success(),
            "agent import failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(profile.path().join("spaces/spaces.json"))?)?;
        assert!(
            registry["spaces"]
                .as_object()
                .unwrap()
                .values()
                .any(|entry| entry["connection"]["subject"]
                    .as_str()
                    .is_some_and(|subject| subject.ends_with(&key)))
        );
        browser.quit().await?;
        Ok(())
    }

    #[cfg(feature = "connection-invites")]
    async fn exercise_hub_agent_setup(browser: &WebDriver, connections: usize) -> Result<()> {
        enter_hub(browser).await?;
        wait_for_displayed(browser, ".hub-account-summary a").await?;
        wait_for_text_containing(browser, "[data-overview-count]", &connections.to_string())
            .await?;
        assert_eq!(
            browser
                .find_all(By::Css("[data-overview-list] .hub-connection"))
                .await?
                .len(),
            connections
        );
        wait_for_displayed(browser, "[data-start-toggle]")
            .await?
            .click()
            .await?;
        let prompt = wait_for_displayed(browser, "[data-start-prompt]").await?;
        assert!(prompt.text().await?.contains("https://tonk.network/mcp"));
        click(browser, "[aria-controls=help-body]").await?;
        click(browser, "[aria-controls=help-connect]").await?;
        wait_for_displayed(browser, "#help-connect p").await?;
        for control in ["help-connect", "help-body"] {
            browser
                .active_element()
                .await?
                .send_keys(Key::Escape)
                .await?;
            wait_for_displayed(
                browser,
                &format!("[aria-controls='{control}'][aria-expanded=false]:focus"),
            )
            .await?;
        }
        browser
            .active_element()
            .await?
            .send_keys(Key::Escape)
            .await?;
        wait_for_displayed(browser, "[data-start-toggle][aria-expanded=false]:focus").await?;
        browser.enter_default_frame().await?;
        Ok(())
    }

    #[cfg(feature = "connection-invites")]
    #[dialog_common::test]
    async fn it_connects_with_an_ordinary_bearer_after_the_issuer_closes(
        env: TestEnvironment,
    ) -> Result<()> {
        let browser = driver_with_prf(&env).await?;
        sign_up(&browser, &env, "ordinary-agent@example.com").await?;
        let key = create_space_awaiting_remote(&browser, "Ordinary agent", true).await?;
        await_url_containing(&browser, &format!("/space/{key}")).await?;
        click_agent_connection_action(&browser).await?;
        await_agent_connection_ready(&browser, &key).await?;
        let invite = copy_agent_connection_link(&browser).await?;
        let prompt = copy_agent_connection_prompt(&browser).await?;
        assert!(!prompt.contains("--switch-account"));
        assert_eq!(prompt.matches(&invite).count(), 1);
        assert_prompt_command(&prompt, &env.tonk_web, &invite)?;
        assert!(invite.contains("#tonk-agent-v2="));
        browser.enter_default_frame().await?;
        let groups = get_json(&browser, "/api/account/connections").await?;
        let groups = successful_body("list issued connection", &groups);
        assert_eq!(
            groups.as_array().context("expected connection list")?.len(),
            1
        );
        assert_eq!(groups[0]["confirmed"], false);
        assert_eq!(groups[0]["targets"].as_array().unwrap().len(), 6);
        assert!(!serde_json::to_string(groups)?.contains("tonk-agent-v"));
        let group_id = groups[0]["id"]
            .as_str()
            .context("missing grant group id")?
            .to_owned();
        let browser_profile = std::fs::read_dir(&env.browser_profile_root)?
            .next()
            .context("browser profile directory missing")??
            .path();
        let pushed = post_json(
            &browser,
            &format!("/api/repository/{key}/branch/main/sync/push"),
            serde_json::json!({}),
        )
        .await?;
        successful_body("publish invitation source", &pushed);
        assert_agent_browser_logs_redacted(&env, &browser).await?;
        browser.quit().await?;

        let profile = tempfile::tempdir()?;
        let mut command = tonk_command_in(&env, &profile);
        command
            .args([
                "join",
                &invite,
                "--name",
                "ordinary-agent",
                "--agent-name",
                "Codex on work laptop",
            ])
            .env("TONK_CONNECTION_ORIGIN", env.tonk_web.as_str())
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(120), command.output())
            .await
            .context("scoped import timed out")??;
        let stdout = String::from_utf8(output.stdout)?;
        let stderr = String::from_utf8(output.stderr)?;
        assert!(!stdout.contains(&invite) && !stderr.contains(&invite));
        assert!(!stdout.contains("tonk-agent-v") && !stderr.contains("tonk-agent-v"));
        assert!(output.status.success(), "scoped import failed: {stderr}");
        assert!(stdout.contains("Agent connection confirmed"));
        assert!(!stdout.contains("Open this URL"));
        let registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(profile.path().join("spaces/spaces.json"))?)?;
        assert!(
            registry
                .get("account")
                .is_none_or(serde_json::Value::is_null)
        );
        let document = "attribute!: &agent-built\n  description: Built after browser shutdown\n  the: test.agent/built\n  as: text\n  cardinality: :one\n";
        let built = run_cli(
            &env,
            &profile,
            &[
                "--space".into(),
                "ordinary-agent".into(),
                "eval".into(),
                "-c".into(),
                document.into(),
                "--no-sync".into(),
            ],
        )
        .await?;
        assert!(built.status.success(), "{}", built.stderr);
        let resumed = run_cli(
            &env,
            &profile,
            &["--space".into(), "ordinary-agent".into(), "join".into()],
        )
        .await?;
        assert!(resumed.status.success(), "{}", resumed.stderr);
        assert!(resumed.stdout.contains("Agent connection confirmed"));

        // Reopen the same browser's on-disk profile, with no live issuer process
        // during either CLI connection. No exported passkey or root key is used.
        let caps = env.chrome_capabilities_for_profile(&browser_profile)?;
        let browser = WebDriver::new(env.chromedriver.as_str(), caps).await?;
        goto(&browser, env.tonk_web.join("settings")?.as_str()).await?;
        wait_for_service_worker(&browser).await?;
        let pulled = post_json(
            &browser,
            &format!("/api/repository/{key}/branch/main/sync/pull"),
            serde_json::json!({}),
        )
        .await?;
        successful_body("read CLI setup acknowledgement", &pulled);
        let groups = get_json(&browser, "/api/account/connections").await?;
        let groups = successful_body("read retained grant group", &groups);
        assert_eq!(groups[0]["id"], group_id);
        assert_eq!(groups[0]["confirmed"], true);
        assert_eq!(groups[0]["spaceName"], "Ordinary agent");
        assert_eq!(groups[0]["installations"].as_array().unwrap().len(), 1);
        assert_eq!(
            groups[0]["installations"][0]["name"],
            "Codex on work laptop"
        );
        goto(&browser, env.tonk_web.as_str()).await?;
        exercise_hub_agent_setup(&browser, 1).await?;
        browser.refresh().await?;
        exercise_hub_agent_setup(&browser, 1).await?;

        open_hub_settings(&browser, &env).await?;
        wait_for_displayed(&browser, &format!("[data-connection-ask='{group_id}']"))
            .await?
            .click()
            .await?;
        click(&browser, &format!("[data-connection-revoke='{group_id}']")).await?;
        wait_for_text_containing(
            &browser,
            "[data-connections-note]",
            "No agent apps are connected",
        )
        .await?;
        browser.enter_default_frame().await?;
        let groups = get_json(&browser, "/api/account/connections").await?;
        let revoked = &successful_body("read removed connection", &groups)[0];
        assert_eq!(revoked["id"], group_id);
        assert_eq!(revoked["status"], "revoked");
        assert!(
            revoked["targets"]
                .as_array()
                .unwrap()
                .iter()
                .all(|target| target["acknowledged"] == true)
        );
        goto(&browser, env.tonk_web.as_str()).await?;
        exercise_hub_agent_setup(&browser, 0).await?;
        browser.refresh().await?;
        exercise_hub_agent_setup(&browser, 0).await?;

        browser.quit().await?;
        let denied = run_cli(
            &env,
            &profile,
            &["--space".into(), "ordinary-agent".into(), "join".into()],
        )
        .await?;
        assert!(!denied.status.success());
        assert!(denied.stderr.contains("revoked"), "{}", denied.stderr);
        assert!(!denied.stdout.contains("Agent connection confirmed"));
        assert!(!denied.stderr.contains("account login"));
        // Offline work continues on what this replica holds. A commit
        // reads the leaf its write lands in, and a replica that pulled by
        // reference holds only the leaves its own reads and writes
        // touched; a write into any other leaf needs the remote, which
        // has just refused this bearer. So the retained work rewrites the
        // declaration this replica made while it was still connected: the
        // leaf holding `&agent-built` is one this replica minted, and a
        // `last` write there supersedes the earlier description without
        // leaving the local archive. A declaration of a fresh attribute
        // would land wherever its hash falls, and whether that leaf is
        // held is a matter of the space's size, not of the bearer.
        let retained = run_cli(&env, &profile, &[
            "--space".into(), "ordinary-agent".into(), "eval".into(), "-c".into(),
            "attribute!: &agent-built\n  description: Retained offline work\n  the: test.agent/built\n  as: text\n  cardinality: :one\n".into(),
            "--no-sync".into(),
        ]).await?;
        assert!(retained.status.success(), "{}", retained.stderr);
        Ok(())
    }

    #[cfg(feature = "connection-invites")]
    #[dialog_common::test]
    async fn settings_hides_unconfirmed_agent_invitations(env: TestEnvironment) -> Result<()> {
        let browser = driver_with_prf(&env).await?;
        sign_up(&browser, &env, "settings-agent-filter@example.com").await?;
        goto(&browser, env.tonk_web.join("settings")?.as_str()).await?;
        enter_hub(&browser).await?;
        wait_for_displayed(&browser, "[data-add-passkey]").await?;
        let result = browser.execute_async(r#"
            const done = arguments[arguments.length - 1];
            const settings = document.querySelector('account-settings');
            const original = settings.api;
            const pending = Array.from({length: 20}, (_, i) => ({id: String(i).padStart(64, '0'), confirmed: false}));
            settings.api = () => Promise.resolve(pending);
            settings.connectionsRefresh();
            const until = async predicate => {
                const deadline = performance.now() + 5000;
                while (!predicate()) {
                    if (performance.now() > deadline) throw new Error('settings did not finish loading');
                    await new Promise(resolve => requestAnimationFrame(resolve));
                }
            };
            (async () => {
                await until(() => !settings.querySelector('[data-agent-connections]').hidden);
                const hidden = settings.querySelectorAll('[data-connection-id]').length;
                settings.api = () => Promise.resolve([...pending, {
                    id: 'a'.repeat(64), subject: 'did:key:fixture', label: 'confirmed fixture',
                    confirmed: true, status: 'active', expiresAt: 2000000000,
                    targets: [{cid: 'fixture', acknowledged: false}]
                }]);
                settings.connectionsRefresh();
                await until(() => settings.querySelectorAll('[data-connection-id]').length === 1);
                settings.api = original;
                done({hidden, confirmed: settings.querySelectorAll('[data-connection-id]').length});
            })().catch(error => { settings.api = original; done({error: error.message}); });
        "#, vec![]).await?;
        assert_eq!(result.json()["hidden"], 0);
        assert_eq!(result.json()["confirmed"], 1);
        browser.quit().await?;
        Ok(())
    }

    #[cfg(feature = "connection-invites")]
    #[dialog_common::test]
    async fn settings_groups_named_agent_access_and_retries_removal(
        env: TestEnvironment,
    ) -> Result<()> {
        let browser = driver_with_prf(&env).await?;
        sign_up(&browser, &env, "settings-named-agents@example.com").await?;
        goto(&browser, env.tonk_web.join("settings")?.as_str()).await?;
        enter_hub(&browser).await?;
        wait_for_displayed(&browser, "[data-add-passkey]").await?;
        let result = browser.execute_async(r#"
            const done = arguments[arguments.length - 1];
            const settings = document.querySelector('account-settings');
            const original = settings.api;
            const until = async predicate => {
                const deadline = performance.now() + 5000;
                while (!predicate()) {
                    if (performance.now() > deadline) throw new Error('settings did not settle');
                    await new Promise(resolve => requestAnimationFrame(resolve));
                }
            };
            const group = (id, subject, status = 'active') => ({
                id: id.repeat(64), subject, recipient: 'did:key:recipient', label: 'issued label',
                spaceName: 'Same display name', confirmed: true, status, expiresAt: 2000000000,
                targets: [{cid: 'one', acknowledged: false}, {cid: 'two', acknowledged: false}]
            });
            const shared = group('a', 'did:key:first');
            shared.installations = [{id: '1'.repeat(32), name: 'Codex on work laptop'},
                {id: '2'.repeat(32), name: '<img src=x onerror=alert(1)>'}];
            const legacy = group('b', 'did:key:second');
            const partial = {...group('c', 'did:key:first', 'partial'),
                targets: [{cid: 'one', acknowledged: true}, {cid: 'two', acknowledged: false, error: 'offline'}]};
            const expired = group('d', 'did:key:inactive-only', 'expired');
            const revoked = {...group('e', 'did:key:second', 'revoked'),
                targets: [{cid: 'one', acknowledged: true}]};
            const pending = {...group('f', 'did:key:hidden'), confirmed: false};
            const terminal = {...group('0', 'did:key:terminal'), requestId: 'terminal'};
            const fixtures = [shared, legacy, partial, expired, revoked, pending, terminal];
            settings.api = () => Promise.resolve(fixtures);
            settings.connectionsRefresh();
            (async () => {
                await until(() => settings.querySelectorAll('[data-connection-id]').length === 3);
                const initial = {
                    rows: [...settings.querySelectorAll('[data-connection-id]')].map(node => node.dataset.connectionId[0]),
                    names: [...settings.querySelectorAll('.connection-record .hub-item-name')].map(node => node.firstChild.textContent.trim()),
                    metas: [...settings.querySelectorAll('.connection-record .hub-item-meta')].map(node => node.textContent),
                    bots: settings.querySelectorAll('.connection-record .hub-bot').length,
                    asksClosed: [...settings.querySelectorAll('[data-connection-ask-for]')].every(node => node.hidden),
                    disclosures: settings.querySelectorAll('[data-connection-id] details').length,
                    injected: settings.querySelectorAll('[data-connections-list] img').length,
                    legacy: settings.querySelector('[data-connection-id="' + legacy.id + '"]').textContent,
                    inactiveRows: settings.querySelectorAll('[data-connection-id="' + expired.id + '"], [data-connection-id="' + revoked.id + '"]').length,
                    retry: settings.querySelector('[data-connection-ask="' + partial.id + '"]').textContent
                };
                // `remove` asks first, in place; the safe answer closes it.
                settings.querySelector('[data-connection-ask="' + shared.id + '"]').click();
                initial.askOpened = !settings.querySelector('[data-connection-ask-for="' + shared.id + '"]').hidden;
                settings.querySelector('[data-connection-ask-for="' + shared.id + '"] [data-ask-keep]').click();
                initial.askKept = settings.querySelector('[data-connection-ask-for="' + shared.id + '"]').hidden;
                settings.api = () => Promise.resolve({...partial, status: 'revoked',
                    targets: partial.targets.map(target => ({...target, acknowledged: true, error: null}))});
                settings.querySelector('[data-connection-revoke="' + partial.id + '"]').click();
                await until(() => !settings.querySelector('[data-connection-id="' + partial.id + '"]'));
                initial.removed = !settings.querySelector('[data-connection-revoke="' + partial.id + '"]');
                settings.api = () => Promise.resolve({...legacy, status: 'revoked',
                    targets: legacy.targets.map(target => ({...target, acknowledged: true}))});
                settings.querySelector('[data-connection-revoke="' + legacy.id + '"]').click();
                await until(() => !settings.querySelector('[data-connection-id="' + legacy.id + '"]'));
                initial.legacyRemoved = true;
                settings.api = () => Promise.resolve([expired, revoked]);
                settings.connectionsRefresh();
                await until(() => settings.querySelector('[data-connections-note]').textContent.startsWith('No agent apps are connected.'));
                initial.inactiveOnlyRows = settings.querySelectorAll('[data-connection-id]').length;
                // New names come from the current projection, not the issue-time label.
                settings.api = () => Promise.resolve([{...shared, spaceName: 'Renamed space'}, {...legacy, spaceName: null}]);
                settings.connectionsRefresh();
                await until(() => settings.querySelectorAll('[data-connection-id]').length === 2);
                initial.renamed = [...settings.querySelectorAll('.connection-record .hub-item-meta')].map(node => node.textContent.split(' · ')[0]);
                // A late response must not repaint after the next refresh.
                let late;
                settings.api = () => new Promise(resolve => { late = resolve; });
                settings.connectionsRefresh();
                settings.api = () => Promise.reject(new Error('offline'));
                settings.connectionsRefresh();
                await until(() => settings.querySelector('[data-connections-status]').textContent.includes('didn’t load'));
                late(fixtures);
                await new Promise(resolve => requestAnimationFrame(resolve));
                initial.error = settings.querySelector('[data-connections-status]').textContent;
                initial.staleRows = settings.querySelectorAll('[data-connection-id]').length;
                initial.errorVisible = !settings.querySelector('[data-agent-connections]').hidden;
                // Retain a rendered fixture for desktop/mobile visual inspection.
                settings.api = () => Promise.resolve(fixtures);
                settings.connectionsRefresh();
                await until(() => settings.querySelectorAll('[data-connection-id]').length === 3);
                done(initial);
            })().catch(error => { settings.api = original; done({error: error.message}); });
        "#, vec![]).await?;
        let state = result.json();
        assert_eq!(state["rows"], serde_json::json!(["a", "b", "c"]), "{state}");
        assert_eq!(
            state["names"],
            serde_json::json!([
                "Codex on work laptop, <img src=x onerror=alert(1)>",
                "Name unavailable",
                "Name unavailable"
            ]),
            "{state}"
        );
        assert!(
            state["metas"].as_array().unwrap().iter().all(|meta| meta
                .as_str()
                .unwrap()
                .starts_with("Same display name · until ")),
            "{state}"
        );
        assert_eq!(state["bots"], 3);
        assert_eq!(state["asksClosed"], true);
        assert_eq!(state["askOpened"], true);
        assert_eq!(state["askKept"], true);
        assert_eq!(state["disclosures"], 0);
        assert_eq!(state["injected"], 0);
        assert!(
            state["legacy"]
                .as_str()
                .unwrap()
                .contains("Name unavailable")
        );
        assert_eq!(state["inactiveRows"], 0);
        assert_eq!(state["legacyRemoved"], true);
        assert_eq!(state["inactiveOnlyRows"], 0);
        assert_eq!(state["retry"], "try again");
        assert_eq!(state["removed"], true);
        assert_eq!(
            state["renamed"],
            serde_json::json!(["Renamed space", "a space"])
        );
        assert_eq!(state["staleRows"], 0);
        assert_eq!(state["errorVisible"], true);
        assert!(state["error"].as_str().unwrap().contains("didn’t load"));
        capture_connection_management(&browser, &"a".repeat(64), "named-access").await?;
        browser.quit().await?;
        Ok(())
    }

    #[cfg(feature = "connection-invites")]
    async fn capture_handoff_page(driver: &WebDriver, name: &str) -> Result<()> {
        if let Some(directory) = std::env::var_os("TONK_HANDOFF_TEST_ARTIFACTS") {
            let directory = std::path::PathBuf::from(directory);
            std::fs::create_dir_all(&directory)?;
            // Optional review capture waits for the shell's entrance animation;
            // test readiness and actions do not depend on this delay.
            tokio::time::sleep(Duration::from_millis(500)).await;
            driver
                .screenshot(&directory.join(format!("{name}.png")))
                .await?;
        }
        Ok(())
    }

    #[cfg(feature = "connection-invites")]
    async fn capture_connection_management(
        browser: &WebDriver,
        group_id: &str,
        prefix: &str,
    ) -> Result<()> {
        if std::env::var_os("TONK_HANDOFF_TEST_ARTIFACTS").is_some() {
            for (name, width, height, dark) in [
                ("desktop", 1200, 900, false),
                ("narrow", 390, 844, false),
                ("short-dark", 390, 540, true),
            ] {
                browser.enter_default_frame().await?;
                browser.set_window_rect(0, 0, width, height).await?;
                ChromeDevTools::new(browser.handle.clone()).execute_cdp_with_params(
                    "Emulation.setDeviceMetricsOverride", serde_json::json!({
                        "width": width, "height": height, "deviceScaleFactor": 1, "mobile": false,
                    })).await?;
                ChromeDevTools::new(browser.handle.clone()).execute_cdp_with_params(
                    "Emulation.setEmulatedMedia", serde_json::json!({ "features": [
                        { "name": "prefers-reduced-motion", "value": "reduce" },
                        { "name": "prefers-color-scheme", "value": if dark { "dark" } else { "light" } },
                    ] })).await?;
                let outer=browser.execute("return {clientWidth:document.documentElement.clientWidth, scrollWidth:document.documentElement.scrollWidth}", vec![]).await?;
                assert_eq!(outer.json()["clientWidth"], serde_json::json!(width));
                assert!(
                    outer.json()["scrollWidth"].as_u64().unwrap() <= u64::from(width),
                    "outer document overflows: {}",
                    outer.json()
                );
                enter_hub(browser).await?;
                let before = browser.execute(r#"const node=document.querySelector('[data-add-passkey]');node.focus();
                    window.__connectionKeys=[];
                    document.addEventListener('keydown',event=>{const key={target:event.target.tagName,cls:event.target.className,key:event.key};window.__connectionKeys.push(key);setTimeout(()=>key.prevented=event.defaultPrevented,0);},{once:true});
                    return {focused:document.activeElement === node, documentFocus:document.hasFocus(),
                        rect:node.getBoundingClientRect().toJSON(), disabled:node.disabled,
                        hiddenAncestor:!!node.closest('[hidden]'), activeTag:document.activeElement.tagName,
                        activeClass:document.activeElement.className,
                        revokes:[...document.querySelectorAll('[data-connection-revoke]')].map(item=>({disabled:item.disabled,tabIndex:item.tabIndex,rect:item.getBoundingClientRect().toJSON(),hiddenAncestor:!!item.closest('[hidden]')}))};"#, vec![]).await?;
                browser
                    .find(By::Css("[data-add-passkey]"))
                    .await?
                    .send_keys(Key::Tab)
                    .await?;
                let focused = browser.execute(r#"const node=document.activeElement;const style=getComputedStyle(node);
                    return {settingsHidden:document.querySelector('[data-settings-view]')?.hidden, accountExpanded:document.querySelector('.account-trigger')?.getAttribute('aria-expanded'), keys:window.__connectionKeys, tag:node.tagName, class:node.className, refresh:node.matches('[data-add-passkey]'), revoke:node.matches('[data-connection-ask]'), visible:node.matches(':focus-visible'),
                        ring:style.outlineStyle !== 'none' || style.boxShadow !== 'none',
                        height:node.getBoundingClientRect().height, animation:style.animationName,
                        clientWidth:document.documentElement.clientWidth, scrollWidth:document.documentElement.scrollWidth };"#, vec![]).await?;
                let state = focused.json();
                assert_eq!(
                    state["revoke"],
                    true,
                    "keyboard focus did not reach revoke: {state}; before={}",
                    before.json()
                );
                assert_eq!(
                    state["visible"], true,
                    "keyboard focus was not visible: {state}"
                );
                assert_eq!(
                    state["ring"], true,
                    "keyboard focus ring was absent: {state}"
                );
                assert!(
                    state["height"].as_f64().unwrap() >= 44.0,
                    "small revoke target: {state}"
                );
                assert_eq!(
                    state["animation"], "none",
                    "reduced-motion control animates: {state}"
                );
                assert_eq!(state["clientWidth"], serde_json::json!(width));
                assert!(
                    state["scrollWidth"].as_u64().unwrap()
                        <= state["clientWidth"].as_u64().unwrap(),
                    "management content overflows horizontally: {state}"
                );
                element(browser, &format!("[data-connection-ask='{group_id}']"))
                    .await?
                    .scroll_into_view()
                    .await?;
                capture_handoff_page(browser, &format!("{prefix}-{name}")).await?;
            }
        }

        Ok(())
    }

    #[cfg(feature = "connection-invites")]
    async fn assert_agent_browser_logs_redacted(
        env: &TestEnvironment,
        browser: &WebDriver,
    ) -> Result<()> {
        if std::env::var_os("TONK_E2E_CHROME_LOG").is_none() {
            return Ok(());
        }
        let endpoint = env
            .chromedriver
            .join(&format!("session/{}/se/log", browser.session_id()))?;
        let logs = reqwest::Client::new()
            .post(endpoint)
            .json(&serde_json::json!({"type":"browser"}))
            .send()
            .await?
            .error_for_status()?
            .json::<serde_json::Value>()
            .await?;
        anyhow::ensure!(logs["value"].is_array(), "browser log capture unavailable");
        anyhow::ensure!(
            !serde_json::to_string(&logs)?.contains("tonk-agent-v"),
            "browser logs disclosed an agent invitation"
        );
        Ok(())
    }

    #[cfg(feature = "connection-invites")]
    async fn import_agent_bearer(
        env: &TestEnvironment,
        profile: &TempDir,
        link: &str,
        alias: &str,
    ) -> Result<serde_json::Value> {
        let directory = profile.path().join(format!("project-{alias}"));
        std::fs::create_dir_all(&directory)?;
        let mut command = tonk_command_in(env, profile);
        command
            .current_dir(&directory)
            .args(["join", link, "--name", alias])
            .env("TONK_CONNECTION_ORIGIN", env.tonk_web.as_str())
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(120), command.output())
            .await
            .context("bearer import timed out")??;
        let stdout = String::from_utf8(output.stdout)?;
        let stderr = String::from_utf8(output.stderr)?;
        anyhow::ensure!(
            !stdout.contains(link)
                && !stderr.contains(link)
                && !stdout.contains("tonk-agent-v")
                && !stderr.contains("tonk-agent-v"),
            "CLI disclosed an invitation in its output"
        );
        anyhow::ensure!(output.status.success(), "scoped import failed: {stderr}");
        anyhow::ensure!(
            stdout.contains("Agent connection confirmed"),
            "CLI omitted confirmation"
        );
        Ok(serde_json::from_slice(&std::fs::read(
            profile.path().join("spaces/spaces.json"),
        )?)?)
    }

    #[cfg(feature = "connection-invites")]
    #[dialog_common::test]
    // ACCT-C14 / HANDOFF-21: multiple holders, independent groups, retained accounts.
    async fn it_keeps_copied_agent_grants_independent_of_cli_accounts(
        env: TestEnvironment,
    ) -> Result<()> {
        // Emulate a retained pre-upgrade registry without invoking the retired
        // account-login command. Exact ambient-authority isolation is also
        // covered by the native connection import tests.
        let retained_profile = tempfile::tempdir()?;
        let registry_file = retained_profile.path().join("spaces/spaces.json");
        std::fs::create_dir_all(registry_file.parent().context("registry parent")?)?;
        let retained = serde_json::json!({
            "spaces": {},
            "account": { "root": "did:key:z6MkgMn9hDxTd2saBSAouyTpPLWUmzrVTXfS1N5yB4TjJ3qL" }
        });
        std::fs::write(&registry_file, serde_json::to_vec(&retained)?)?;
        let before: serde_json::Value = serde_json::from_slice(&std::fs::read(&registry_file)?)?;
        anyhow::ensure!(
            before["account"].is_object(),
            "fixture has no existing CLI account"
        );
        let previous_profiles = std::fs::read_dir(&env.browser_profile_root)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        let browser = driver_with_prf(&env).await?;
        let browser_profile = std::fs::read_dir(&env.browser_profile_root)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .find(|path| !previous_profiles.contains(path))
            .context("issuer profile missing")?;
        sign_up(&browser, &env, "agent-issuer@example.com").await?;
        let key = create_space_awaiting_remote(&browser, "Independent agents", true).await?;
        await_url_containing(&browser, &format!("/space/{key}")).await?;
        click_agent_connection_action(&browser).await?;
        await_agent_connection_ready(&browser, &key).await?;
        let first = copy_agent_connection_link(&browser)
            .await
            .context("copy first tool connection")?;
        let one = poll_json(
            &browser,
            "/api/account/connections",
            "first issued group",
            |body| body.as_array().is_some_and(|rows| rows.len() == 1),
        )
        .await?;
        let first_id = one[0]["id"]
            .as_str()
            .context("first id missing")?
            .to_owned();
        // A browser restart loses the worker-session bearer. Explicitly opening
        // connect agent then creates a separate identity; a page reload does not.
        browser.quit().await?;
        let caps = env.chrome_capabilities_for_profile(&browser_profile)?;
        let browser = WebDriver::new(env.chromedriver.as_str(), caps).await?;
        goto(
            &browser,
            env.tonk_web.join(&format!("space/{key}"))?.as_str(),
        )
        .await?;
        wait_for_service_worker(&browser).await?;
        click_agent_connection_action(&browser).await?;
        await_agent_connection_ready(&browser, &key).await?;
        let second = copy_agent_connection_link(&browser)
            .await
            .context("copy second tool connection")?;
        anyhow::ensure!(
            first != second,
            "explicit tool action reused the first bearer"
        );
        let two = poll_json(
            &browser,
            "/api/account/connections",
            "explicit second issued group",
            |body| body.as_array().is_some_and(|rows| rows.len() == 2),
        )
        .await?;
        let sibling = two
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] != first_id)
            .context("second group missing")?;
        anyhow::ensure!(
            sibling["recipient"] != one[0]["recipient"],
            "new invite reused recipient key"
        );
        let sibling_id = sibling["id"]
            .as_str()
            .context("second id missing")?
            .to_owned();
        let pushed = post_json(
            &browser,
            &format!("/api/repository/{key}/branch/main/sync/push"),
            serde_json::json!({}),
        )
        .await?;
        successful_body("publish source", &pushed);
        assert_agent_browser_logs_redacted(&env, &browser).await?;
        browser.quit().await?;

        let empty = tempfile::tempdir()?;
        let first_registry = import_agent_bearer(&env, &empty, &first, "holder").await?;
        assert!(
            first_registry
                .get("account")
                .is_none_or(serde_json::Value::is_null)
        );
        let schema = "attribute!: &agent-title\n  description: Agent note title\n  the: test.agent/title\n  as: text\n  cardinality: :one\nconcept!: &agent-note\n  description: Agent authored note\n  with:\n    title: agent-title\nattribute!: &agent-html\n  description: Agent page body\n  the: \"text/html\"\n  as: text\n  cardinality: :many\nconcept!: &agent-page\n  description: Agent authored page\n  with:\n    body: agent-html\n";
        for document in [
            schema,
            "agent-note!: &agent-note-one\n  title: Built with scoped authority\nagent-page!: &agent-page-one\n  body: '<h1>Scoped browser build</h1>'\n",
        ] {
            let built = run_cli(
                &env,
                &empty,
                &[
                    "--space".into(),
                    "holder".into(),
                    "eval".into(),
                    "-c".into(),
                    document.into(),
                ],
            )
            .await?;
            anyhow::ensure!(
                built.status.success(),
                "scoped build failed: {}",
                built.stderr
            );
        }
        let asset = empty.path().join("agent-asset.txt");
        std::fs::write(&asset, "scoped browser blob readback")?;
        let added = run_cli(
            &env,
            &empty,
            &[
                "--space".into(),
                "holder".into(),
                "blob".into(),
                "add".into(),
                asset.to_string_lossy().into_owned(),
            ],
        )
        .await?;
        anyhow::ensure!(
            added.status.success(),
            "scoped blob add failed: {}",
            added.stderr
        );
        let blob = added.stdout.trim().to_owned();
        anyhow::ensure!(
            blob.starts_with("asset:"),
            "blob add omitted its content reference"
        );
        let second_registry =
            import_agent_bearer(&env, &retained_profile, &first, "holder").await?;
        assert_eq!(
            second_registry["spaces"]["holder"]["connection"],
            first_registry["spaces"]["holder"]["connection"]
        );
        let sibling_registry =
            import_agent_bearer(&env, &retained_profile, &second, "sibling").await?;
        anyhow::ensure!(
            sibling_registry["spaces"]["holder"]["site"]
                != sibling_registry["spaces"]["sibling"]["site"],
            "independent grants shared a local replica"
        );
        assert_eq!(sibling_registry["account"], before["account"]);
        for (name, entry) in before["spaces"]
            .as_object()
            .context("prior spaces missing")?
        {
            assert_eq!(&sibling_registry["spaces"][name], entry);
        }
        let readback = run_cli(
            &env,
            &retained_profile,
            &[
                "--space".into(),
                "holder".into(),
                "blob".into(),
                "cat".into(),
                blob,
            ],
        )
        .await?;
        anyhow::ensure!(
            readback.status.success(),
            "blob readback failed: {}",
            readback.stderr
        );
        assert_eq!(readback.stdout, "scoped browser blob readback");
        let caps = env.chrome_capabilities_for_profile(&browser_profile)?;
        let browser = WebDriver::new(env.chromedriver.as_str(), caps).await?;
        goto(&browser, env.tonk_web.join("settings")?.as_str()).await?;
        wait_for_service_worker(&browser).await?;
        // The page-only bearer is deliberately gone after a browser restart.
        // Existing public grant records must make a fresh invitation explicit.
        goto(
            &browser,
            env.tonk_web.join(&format!("space/{key}"))?.as_str(),
        )
        .await?;
        enter_guest(&browser).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let surface = loop {
            let surface = browser.execute(
                r#"const bar=document.querySelector('tonk-fab');
                   const agent=bar?.querySelector('tonk-agent-panel');
                   const panel=bar?.shadowRoot?.querySelector('#agent-panel');
                   if (!panel || typeof agent?.__tonkReset !== 'function') return null;
                   return { hidden:panel.hidden, hasLink:!!panel.querySelector('.panel-copytext')?.textContent };"#,
                vec![],
            ).await?;
            if !surface.json().is_null() {
                break surface;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "restarted agent panel never mounted"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        browser.enter_default_frame().await?;
        anyhow::ensure!(
            surface.json()["hidden"] == true && surface.json()["hasLink"] == false,
            "restart exposed a retained agent bearer: {}",
            surface.json()
        );
        let after_restart = get_json(&browser, "/api/account/connections").await?;
        assert_eq!(
            successful_body("restart did not issue new grants", &after_restart)
                .as_array()
                .unwrap()
                .len(),
            2
        );
        goto(&browser, env.tonk_web.join("settings")?.as_str()).await?;
        let pulled = post_json(
            &browser,
            &format!("/api/repository/{key}/branch/main/sync/pull"),
            serde_json::json!({}),
        )
        .await?;
        successful_body("read both acknowledgements", &pulled);
        let confirmed = get_json(&browser, "/api/account/connections").await?;
        let confirmed = successful_body("confirmed groups", &confirmed);
        assert!(
            confirmed
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["confirmed"] == true)
        );
        let shared = confirmed
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == first_id)
            .unwrap();
        assert_eq!(shared["installations"].as_array().unwrap().len(), 2);
        assert_ne!(
            shared["installations"][0]["id"],
            shared["installations"][1]["id"]
        );
        assert_eq!(confirmed.as_array().unwrap().len(), 2);
        goto(&browser, env.tonk_web.as_str()).await?;
        exercise_hub_agent_setup(&browser, 2).await?;
        browser.refresh().await?;
        exercise_hub_agent_setup(&browser, 2).await?;
        let revoked = post_json(
            &browser,
            &format!("/api/account/connections/{first_id}/revoke"),
            serde_json::json!({}),
        )
        .await?;
        let revoked = successful_body("revoke issued invitation", &revoked);
        assert!(
            revoked["targets"]
                .as_array()
                .unwrap()
                .iter()
                .all(|target| target["acknowledged"] == true)
        );
        let groups = get_json(&browser, "/api/account/connections").await?;
        let sibling = successful_body("sibling remains active", &groups)
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == sibling_id)
            .context("sibling disappeared")?;
        assert!(
            sibling["targets"]
                .as_array()
                .unwrap()
                .iter()
                .all(|target| target["acknowledged"] == false)
        );
        browser.refresh().await?;
        exercise_hub_agent_setup(&browser, 1).await?;
        browser.quit().await?;
        for holder in [&empty, &retained_profile] {
            let denied = run_cli(
                &env,
                holder,
                &["--space".into(), "holder".into(), "join".into()],
            )
            .await?;
            anyhow::ensure!(
                !denied.status.success() && denied.stderr.contains("revoked"),
                "revoked holder was not denied"
            );
            anyhow::ensure!(
                !denied.stdout.contains("Agent connection confirmed")
                    && !denied.stderr.contains("account login"),
                "revoked holder confirmed or requested fallback"
            );
        }
        let survives = run_cli(
            &env,
            &retained_profile,
            &["--space".into(), "sibling".into(), "join".into()],
        )
        .await?;
        anyhow::ensure!(
            survives.status.success(),
            "independent invitation was revoked: {}",
            survives.stderr
        );
        let after: serde_json::Value = serde_json::from_slice(&std::fs::read(&registry_file)?)?;
        assert_eq!(after["account"], before["account"]);
        Ok(())
    }

    #[dialog_common::test]
    async fn local_space_link_preserves_identity_data_and_uses_the_browser_account(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, "local-space-link@example.com").await?;
        let account = get_json(&driver, "/api/account").await?;
        let account_root = successful_body("selected browser account", &account)["rootDid"]
            .as_str()
            .context("account response omitted rootDid")?
            .to_owned();

        let profile = tempfile::tempdir()?;
        let created = run_cli(
            &env,
            &profile,
            &["space".into(), "new".into(), "garden".into()],
        )
        .await?;
        anyhow::ensure!(
            created.status.success(),
            "space new failed: {}",
            created.stderr
        );
        let subject = created
            .stdout
            .lines()
            .find_map(|line| line.strip_prefix("DID: "))
            .context("space new omitted its DID")?
            .to_owned();
        let key = subject.clone();
        let marker = r#"attribute!: &local-space-link-proof
  the:         xyz.tonk.e2e/local-space-link-proof
  as:          text
  cardinality: :one
  description: local space link e2e marker
"#;
        let wrote = run_cli(
            &env,
            &profile,
            &[
                "--space".into(),
                "garden".into(),
                "eval".into(),
                "-c".into(),
                marker.into(),
                "--no-sync".into(),
            ],
        )
        .await?;
        anyhow::ensure!(
            wrote.status.success(),
            "local write failed: {}",
            wrote.stderr
        );

        // A retained pre-upgrade account is deliberately unrelated. The
        // browser, not ambient CLI state, must choose the owner.
        let registry_file = profile.path().join("spaces/spaces.json");
        let mut registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_file)?)?;
        let unrelated = "did:key:z6MkgMn9hDxTd2saBSAouyTpPLWUmzrVTXfS1N5yB4TjJ3qL";
        registry["account"] = serde_json::json!({ "root": unrelated });
        std::fs::write(&registry_file, serde_json::to_vec_pretty(&registry)?)?;

        // Fail the first browser completion request. The settings page must
        // retain the exact request and retry it on reload while the terminal
        // continues waiting on the same callback.
        ChromeDevTools::new(driver.handle.clone())
            .execute_cdp_with_params(
                "Page.addScriptToEvaluateOnNewDocument",
                serde_json::json!({"source": r#"
                    (() => {
                      const patchFetch = target => {
                        if (!target || target.__tonkFailLocalLinkOnce) return;
                        target.__tonkFailLocalLinkOnce = true;
                        const nativeFetch = target.fetch.bind(target);
                        target.fetch = (input, init) => {
                          const url = typeof input === 'string' ? input : input.url;
                          const storage = target.top.localStorage;
                          if (url.endsWith('/api/local-space-link/complete') &&
                              storage.getItem('tonk:test:fail-local-link-once') !== 'done') {
                            storage.setItem('tonk:test:fail-local-link-once', 'done');
                            return Promise.resolve(new target.Response('injected retry', {status: 503}));
                          }
                          return nativeFetch(input, init);
                        };
                      };
                      const patchFrames = () => {
                        patchFetch(window);
                        document.querySelectorAll('iframe').forEach(frame => {
                          try { patchFetch(frame.contentWindow); } catch (_) {}
                        });
                      };
                      patchFrames();
                      new MutationObserver(patchFrames).observe(document, {
                        childList: true,
                        subtree: true,
                      });
                      addEventListener('DOMContentLoaded', patchFrames);
                    })();
                "#}),
            )
            .await?;

        let mut command = tonk_command_in(&env, &profile);
        command.args([
            "space",
            "link",
            "garden",
            "--no-open",
            "--via",
            env.tonk_web.join("settings/link")?.as_str(),
        ]);
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let mut stdout = BufReader::new(child.stdout.take().context("CLI stdout was not piped")?);
        let mut stderr = child.stderr.take().context("CLI stderr was not piped")?;
        let mut heading = String::new();
        let mut url_line = String::new();
        tokio::time::timeout(Duration::from_secs(20), async {
            stdout.read_line(&mut heading).await?;
            stdout.read_line(&mut url_line).await?;
            Ok::<(), std::io::Error>(())
        })
        .await
        .context("timed out waiting for local-space approval URL")??;
        if heading.is_empty() {
            let status = child.wait().await?;
            let mut stderr_text = String::new();
            use tokio::io::AsyncReadExt as _;
            stderr.read_to_string(&mut stderr_text).await?;
            return Err(anyhow!(
                "the CLI exited before printing the local-space approval URL ({status}); its stderr: {stderr_text}"
            ));
        }
        assert_eq!(heading.trim_end(), "Approve this space in Tonk:");
        let approval_url = url::Url::parse(url_line.trim())?;
        assert_eq!(approval_url.path(), "/settings/link");
        assert_eq!(
            approval_url
                .query_pairs()
                .find(|(key, _)| key == "intent")
                .map(|(_, value)| value.into_owned())
                .as_deref(),
            Some("local-space-link")
        );

        goto(&driver, approval_url.as_str()).await?;
        enter_guest(&driver).await?;
        wait_for_displayed(&driver, "account-settings [data-pane=\"local-link\"]").await?;
        wait_for_text(&driver, "[data-local-link-name]", "garden").await?;
        assert_eq!(
            element(&driver, "[data-local-link-did]")
                .await?
                .text()
                .await?,
            subject
        );
        click(&driver, "[data-local-link-approve]").await?;
        // Approval visits the loopback callback and redirects the top page
        // back to Tonk with the signed approval and targeted invitation.
        // Wait for that round trip before entering the replacement guest;
        // otherwise Chrome can reset us to the top context after we enter the
        // old frame but before the continuation page finishes navigating.
        driver.enter_default_frame().await?;
        let redirect_deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let current = driver.current_url().await?;
            let returned = current.path() == "/settings/link"
                && current
                    .query_pairs()
                    .any(|(key, value)| key == "approval" && !value.is_empty())
                && current
                    .query_pairs()
                    .any(|(key, value)| key == "invite" && !value.is_empty());
            if returned {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < redirect_deadline,
                "browser did not return from local-space approval; current URL was {current}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        enter_guest(&driver).await?;
        // Provisioning returns through the same loopback bridge. The CLI
        // publishes the local branch while that callback waits, then redirects
        // the top page to the signed `provisioned` continuation. Re-enter the
        // replacement guest instead of observing the first continuation's
        // iframe after its top-level navigation has been superseded.
        driver.enter_default_frame().await?;
        let provisioned_deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let current = driver.current_url().await?;
            if current.path() == "/settings/link"
                && current
                    .query_pairs()
                    .any(|(key, value)| key == "provisioned" && !value.is_empty())
            {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < provisioned_deadline,
                "browser did not return after local-space provisioning; current URL was {current}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        enter_guest(&driver).await?;
        let continuation = tokio::time::timeout(
            Duration::from_secs(5),
            wait_for_text_containing(&driver, "[data-ceremony-status]", "Reload to retry"),
        )
        .await;
        if !matches!(continuation, Ok(Ok(()))) {
            let current = driver.current_url().await?;
            let workspace = driver
                .execute(
                    r#"const status=document.querySelector('[data-ceremony-status]');
                    return {
                      statusText: status?.textContent,
                      statusHidden: status?.hidden,
                      fetchPatched: window.__tonkFailLocalLinkOnce === true,
                      failedOnce: localStorage.getItem('tonk:test:fail-local-link-once'),
                      readyState: document.readyState,
                    };"#,
                    vec![],
                )
                .await
                .map(|value| value.json().clone());
            let source = driver.source().await.unwrap_or_default();
            return Err(anyhow!(
                "local-space continuation stopped at {current}; result={continuation:?}; workspace={workspace:?}; page={}",
                source.chars().take(1_000).collect::<String>()
            ));
        }
        driver.enter_default_frame().await?;
        driver.refresh().await?;

        let completion_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            if child.try_wait()?.is_some() {
                break;
            }
            if tokio::time::Instant::now() >= completion_deadline {
                let current = driver.current_url().await?;
                let workspace = if current.path() == "/settings/link" {
                    driver.enter_default_frame().await?;
                    match driver.find(By::Css("tonk-site > iframe")).await {
                        Ok(frame) => {
                            frame.enter_frame().await?;
                            driver
                                .execute(
                                    r#"const status=document.querySelector('[data-ceremony-status]');
                            return {
                              statusText: status?.textContent,
                              statusHidden: status?.hidden,
                              finishing: document.querySelector('account-settings')
                                ?.hasAttribute('data-local-link-finishing'),
                            };"#,
                                    vec![],
                                )
                                .await
                                .map(|value| value.json().clone())
                        }
                        Err(error) => Ok(serde_json::json!({
                            "guestUnavailable": error.to_string()
                        })),
                    }
                } else {
                    Ok(serde_json::json!({ "notSettings": true }))
                };
                return Err(anyhow!(
                    "browser did not deliver local-space completion; current={current}; workspace={workspace:?}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let prefix = format!("{heading}{url_line}");
        let linked = finish_link(&mut child, &mut stdout, &mut stderr, prefix).await?;
        anyhow::ensure!(
            linked.status.success(),
            "space link failed: {}",
            linked.stderr
        );
        anyhow::ensure!(linked.stdout.contains(&format!("DID: {subject}")));
        anyhow::ensure!(
            linked
                .stdout
                .contains(&format!("Linked space 'garden' to {account_root}"))
        );

        // The same browser account can pull the CLI's published content, and
        // the identifiable local fact is present on that exact repository.
        driver.enter_default_frame().await?;
        goto(&driver, env.tonk_web.join("settings")?.as_str()).await?;
        wait_for_service_worker(&driver).await?;
        // Completion records the space in the account directory. A fresh
        // worker mounts directory-listed replicas lazily before branch routes
        // can address their IndexedDB database.
        let mut mounted = get_json(&driver, &format!("/api/repository/{key}")).await?;
        let first_mount = mounted.clone();
        for _ in 0..30 {
            if mounted["status"]
                .as_u64()
                .is_some_and(|status| status == 200)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            mounted = get_json(&driver, &format!("/api/repository/{key}")).await?;
        }
        anyhow::ensure!(
            mounted["status"]
                .as_u64()
                .is_some_and(|status| (200..300).contains(&status)),
            "mount linked local space failed; first={first_mount}; final={mounted}"
        );
        let pulled = post_json(
            &driver,
            &format!("/api/repository/{key}/branch/main/sync/pull"),
            serde_json::json!({}),
        )
        .await?;
        successful_body("pull linked local space", &pulled);
        anyhow::ensure!(
            owner_sees(&driver, &key, "local-space-link-proof").await?,
            "the browser account did not receive the original local fact"
        );

        // A fresh CLI process uses the retained space authority directly;
        // the unrelated legacy account remains untouched and is not exposed
        // by status.
        let pulled = run_cli(
            &env,
            &profile,
            &["--space".into(), "garden".into(), "pull".into()],
        )
        .await?;
        anyhow::ensure!(
            pulled.status.success(),
            "CLI pull failed: {}",
            pulled.stderr
        );
        let status = run_cli(
            &env,
            &profile,
            &[
                "--space".into(),
                "garden".into(),
                "status".into(),
                "--json".into(),
            ],
        )
        .await?;
        anyhow::ensure!(
            status.status.success(),
            "CLI status failed: {}",
            status.stderr
        );
        let status: serde_json::Value = serde_json::from_str(&status.stdout)?;
        assert_eq!(status["schemaVersion"], "tonk.status.v3");
        assert!(status.get("account").is_none());
        let registry: serde_json::Value = serde_json::from_slice(&std::fs::read(&registry_file)?)?;
        assert_eq!(registry["account"]["root"], unrelated);

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn local_space_link_decline_preserves_the_local_space(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, "local-space-link-decline@example.com").await?;
        let profile = tempfile::tempdir()?;
        let created = run_cli(
            &env,
            &profile,
            &["space".into(), "new".into(), "garden".into()],
        )
        .await?;
        anyhow::ensure!(
            created.status.success(),
            "space new failed: {}",
            created.stderr
        );
        let subject = created
            .stdout
            .lines()
            .find_map(|line| line.strip_prefix("DID: "))
            .context("space new omitted its DID")?
            .to_owned();
        let registry_file = profile.path().join("spaces/spaces.json");
        let registry_before = std::fs::read(&registry_file)?;

        let mut command = tonk_command_in(&env, &profile);
        command.args([
            "space",
            "link",
            "garden",
            "--no-open",
            "--via",
            env.tonk_web.join("settings/link")?.as_str(),
        ]);
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let mut stdout = BufReader::new(child.stdout.take().context("CLI stdout was not piped")?);
        let mut stderr = child.stderr.take().context("CLI stderr was not piped")?;
        let mut heading = String::new();
        let mut url_line = String::new();
        tokio::time::timeout(Duration::from_secs(20), async {
            stdout.read_line(&mut heading).await?;
            stdout.read_line(&mut url_line).await?;
            Ok::<(), std::io::Error>(())
        })
        .await
        .context("timed out waiting for local-space approval URL")??;

        goto(&driver, url_line.trim()).await?;
        enter_guest(&driver).await?;
        wait_for_displayed(&driver, "account-settings [data-pane=\"local-link\"]").await?;
        assert_eq!(
            element(&driver, "[data-local-link-did]")
                .await?
                .text()
                .await?,
            subject
        );
        click(&driver, "[data-local-link-decline]").await?;

        let declined = finish_link(
            &mut child,
            &mut stdout,
            &mut stderr,
            format!("{heading}{url_line}"),
        )
        .await?;
        anyhow::ensure!(
            !declined.status.success(),
            "declined link unexpectedly succeeded"
        );
        anyhow::ensure!(
            declined.stderr.contains("space link declined"),
            "decline did not reach the waiting CLI: {}",
            declined.stderr
        );
        assert_eq!(std::fs::read(&registry_file)?, registry_before);
        let status = run_cli(
            &env,
            &profile,
            &[
                "--space".into(),
                "garden".into(),
                "status".into(),
                "--json".into(),
            ],
        )
        .await?;
        anyhow::ensure!(
            status.status.success(),
            "local space became unusable: {}",
            status.stderr
        );
        let status: serde_json::Value = serde_json::from_str(&status.stdout)?;
        assert_eq!(status["space"]["name"], "garden");
        assert!(status.get("account").is_none());
        let listed = run_cli(&env, &profile, &["space".into(), "--json".into()]).await?;
        anyhow::ensure!(
            listed.status.success(),
            "space listing failed: {}",
            listed.stderr
        );
        let listed: serde_json::Value = serde_json::from_str(&listed.stdout)?;
        assert!(
            listed["rows"].as_array().is_some_and(|spaces| spaces
                .iter()
                .any(|space| { space["name"] == "garden" && space["subject"] == subject })),
            "decline changed the local space identity: {listed}"
        );

        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn local_space_link_survives_fresh_account_creation(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        let profile = tempfile::tempdir()?;
        let created = run_cli(
            &env,
            &profile,
            &["space".into(), "new".into(), "garden".into()],
        )
        .await?;
        anyhow::ensure!(
            created.status.success(),
            "space new failed: {}",
            created.stderr
        );
        let subject = created
            .stdout
            .lines()
            .find_map(|line| line.strip_prefix("DID: "))
            .context("space new omitted its DID")?
            .to_owned();

        let mut command = tonk_command_in(&env, &profile);
        command.args([
            "space",
            "link",
            "garden",
            "--no-open",
            "--via",
            env.tonk_web.join("settings/link")?.as_str(),
        ]);
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let mut stdout = BufReader::new(child.stdout.take().context("CLI stdout was not piped")?);
        let mut stderr = child.stderr.take().context("CLI stderr was not piped")?;
        let mut heading = String::new();
        let mut url_line = String::new();
        tokio::time::timeout(Duration::from_secs(20), async {
            stdout.read_line(&mut heading).await?;
            stdout.read_line(&mut url_line).await?;
            Ok::<(), std::io::Error>(())
        })
        .await
        .context("timed out waiting for local-space approval URL")??;

        goto(&driver, url_line.trim()).await?;
        // Signed out, the request page is a wall whose sign in raises the
        // account ceremony.
        enter_guest(&driver).await?;
        wait_for_displayed(&driver, "[data-signed-out-wall] .fabb-task-title").await?;
        click(&driver, "[data-signed-out-sign-in]").await?;
        driver.enter_default_frame().await?;
        await_register_dialog(&driver).await?;
        let presentation = driver
            .execute(
                r#"
            const host = document.querySelector('#tonk-register');
            const card = host.querySelector('.fabb-task');
            return { task: host.hasAttribute('data-account-task'),
                radius: getComputedStyle(card).borderRadius,
                width: Math.round(card.getBoundingClientRect().width),
                body: !!host.querySelector('.fabb-request') };
        "#,
                Vec::new(),
            )
            .await?;
        assert_eq!(presentation.json()["task"], true, "{presentation:?}");
        assert_eq!(presentation.json()["radius"], "12px", "{presentation:?}");
        assert_eq!(presentation.json()["width"], 480, "{presentation:?}");
        assert_eq!(presentation.json()["body"], true, "{presentation:?}");
        let email = "local-space-link-fresh-account@example.com";
        run_cluster_ceremony(&driver, email).await?;
        wait_for_displayed(&driver, "#tonk-register-resend").await?;
        enter_hub(&driver).await?;
        let toast = driver
            .execute(
                r#"
            return !!document.querySelector('.account-email-notice')?.getClientRects().length;
        "#,
                Vec::new(),
            )
            .await?;
        assert_eq!(
            toast.json(),
            &serde_json::json!(false),
            "duplicate email reminder"
        );
        driver.enter_default_frame().await?;
        activate_in_another_tab(&driver, &env, email).await?;

        let continuation_deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        loop {
            let current = driver.current_url().await?;
            let dialog_gone = driver.find_all(By::Css("#tonk-register")).await?.is_empty();
            if current.path() == "/settings/link" && dialog_gone {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < continuation_deadline,
                "account creation lost the local-space continuation; current URL was {current}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        wait_for_service_worker(&driver).await?;
        enter_guest(&driver).await?;
        wait_for_displayed(&driver, "account-settings [data-pane=\"local-link\"]").await?;
        assert_eq!(
            element(&driver, "[data-local-link-did]")
                .await?
                .text()
                .await?,
            subject
        );

        // End the test without publishing; cancellation is already the
        // independently verified terminal path and keeps this case focused on
        // preservation across account creation.
        click(&driver, "[data-local-link-decline]").await?;
        let declined = finish_link(
            &mut child,
            &mut stdout,
            &mut stderr,
            format!("{heading}{url_line}"),
        )
        .await?;
        anyhow::ensure!(
            !declined.status.success(),
            "declined link unexpectedly succeeded"
        );

        driver.quit().await?;
        Ok(())
    }

    /// A listener standing in for a waiting `tonk account login --via`.
    ///
    /// The CLI's half is a loopback server that accepts a bodyless GET, serves
    /// a fragment bridge, then accepts one same-origin form POST. A test needs
    /// no CLI process to play that part, only the same contract. It hands back
    /// whatever the page delivered.
    /// The one-shot slot a delivered authorization lands in.
    type Delivery =
        std::sync::Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<Delivered>>>>;
    /// The outcome field, its value, and where the page asked to be sent back.
    type Delivered = (String, String, Option<String>);

    async fn waiting_cli() -> Result<(String, tokio::sync::oneshot::Receiver<Delivered>)> {
        use axum::extract::{Form, State};
        use std::collections::HashMap;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let url = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(sender)));

        async fn deliver(
            State(slot): State<Delivery>,
            Form(form): Form<HashMap<String, String>>,
        ) -> &'static str {
            // The page posts the outcome alongside a `redirect` field; the
            // outcome field is the one under test.
            let (field, value) = ["authorize", "deny"]
                .into_iter()
                .find_map(|key| form.get(key).map(|value| (key.to_owned(), value.clone())))
                .unwrap_or_else(|| ("none".to_owned(), String::new()));
            let redirect = form.get("redirect").cloned();
            if let Ok(mut slot) = slot.lock()
                && let Some(sender) = slot.take()
            {
                let _ = sender.send((field, value, redirect));
            }
            "received"
        }

        async fn bridge() -> axum::response::Html<&'static str> {
            axum::response::Html(
                r##"<!doctype html>
<meta charset="utf-8">
<p>Returning authorization to Tonk…</p>
<script>
  const fields = new URLSearchParams(window.location.hash.slice(1));
  history.replaceState(null, "", window.location.pathname + window.location.search);
  const form = document.createElement("form");
  form.method = "post";
  form.action = window.location.pathname + window.location.search;
  for (const [name, value] of fields) {
    const input = document.createElement("input");
    input.type = "hidden";
    input.name = name;
    input.value = value;
    form.appendChild(input);
  }
  document.body.appendChild(form);
  form.submit();
</script>
"##,
            )
        }

        let app = axum::Router::new()
            .route("/", axum::routing::get(bridge).post(deliver))
            .with_state(slot);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok((url, receiver))
    }

    /// The browser half of `tonk account login --via`: the page reads the
    /// waiting profile's DID and callback out of the URL, runs a real passkey
    /// ceremony, and returns the grant through the loopback bridge.
    ///
    /// No CLI process is involved — a listener plays its part, since what the
    /// CLI contributes is one loopback endpoint and a contract. What this
    /// proves is the half the CLI tests cannot: that the ceremony runs and
    /// the page delivers something the CLI would accept.
    #[dialog_common::test]
    async fn it_rejects_the_wrong_account_for_an_agent_handoff(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, EMAIL).await?;
        let before = get_json(&driver, "/api/identity/root").await?;
        let (callback, mut delivered) = waiting_cli().await?;
        let expected = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
        let mut url = env.tonk_web.join("settings/link")?;
        url.query_pairs_mut()
            .append_pair("audience", expected)
            .append_pair("callback", &callback)
            .append_pair("expectedAccount", expected);
        goto(&driver, url.as_str()).await?;
        enter_hub(&driver).await?;
        wait_for_displayed(&driver, "account-settings [data-pane=\"link\"]").await?;
        // The account reads as its name, as the hub's bar shows it; the
        // email stands in only while no name row has arrived.
        wait_for_text(&driver, "[data-link-account-cell]", "Tab Owner").await?;
        click(&driver, "[data-link-approve]").await?;
        enter_hub(&driver).await?;
        wait_for_text_containing(
            &driver,
            "[data-link-error]",
            "this handoff requires account",
        )
        .await?;
        assert!(
            matches!(
                delivered.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ),
            "wrong-account approval must not deliver a grant"
        );
        let after = get_json(&driver, "/api/identity/root").await?;
        assert_eq!(
            successful_body("before", &before)["rootDid"],
            successful_body("after", &after)["rootDid"]
        );
        driver.quit().await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_authorizes_a_waiting_cli_from_the_browser(env: TestEnvironment) -> Result<()> {
        use base64::Engine as _;

        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, EMAIL).await?;

        let root = get_json(&driver, "/api/identity/root").await?;
        let expected = successful_body("expected account", &root)["rootDid"]
            .as_str()
            .context("root DID missing")?
            .to_owned();
        let (callback, delivered) = waiting_cli().await?;
        let audience = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
        let mut url = env.tonk_web.join("settings/link")?;
        url.query_pairs_mut()
            .append_pair("audience", audience)
            .append_pair("callback", &callback)
            .append_pair("expectedAccount", &expected)
            .append_pair("name", "Work laptop");
        goto(&driver, url.as_str()).await?;

        // Show the granting account's email; protocol identifiers stay
        // on the approval control rather than in the visible details.
        enter_hub(&driver).await?;
        wait_for_displayed(&driver, "account-settings [data-pane=\"link\"]").await?;
        assert!(
            driver
                .find_all(By::Css("[data-link-did]"))
                .await?
                .is_empty()
        );
        assert_eq!(
            element(&driver, "[data-link-approve]")
                .await?
                .attr("data-audience")
                .await?,
            Some(audience.to_owned())
        );
        // The account reads as its name, as the hub's bar shows it; the
        // email stands in only while no name row has arrived.
        wait_for_text(&driver, "[data-link-account-cell]", "Tab Owner").await?;

        // The passkey is asked for on the approving click itself, so the
        // watch on what it allows goes in before that click.
        driver.enter_default_frame().await?;
        driver
            .execute(
                r#"window.__cliLinkAllowCredentials = "not called";
                   const realGet = navigator.credentials.get.bind(navigator.credentials);
                   navigator.credentials.get = options => {
                     window.__cliLinkAllowCredentials =
                       options?.publicKey?.allowCredentials?.length ?? null;
                     return realGet(options);
                   };"#,
                Vec::new(),
            )
            .await?;
        enter_hub(&driver).await?;
        click(&driver, "[data-link-approve]").await?;
        driver.enter_default_frame().await?;
        // Read on this page: the approval ends by leaving it for the
        // callback, where the watch is gone and reads as nothing.
        let home = env.tonk_web.origin().ascii_serialization();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let allowed = loop {
            let seen = driver
                .execute(
                    "return [location.origin, window.__cliLinkAllowCredentials]",
                    Vec::new(),
                )
                .await?;
            let seen = seen.json();
            anyhow::ensure!(
                seen[0] == home.as_str(),
                "the page left before the passkey was seen being asked for: {seen}"
            );
            if seen[1] != "not called" {
                break seen[1].clone();
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "approving never asked for the passkey"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert_eq!(
            allowed,
            serde_json::Value::Null,
            "CLI linking must let the passkey provider offer any credential for this account"
        );

        // Generous: approving runs a passkey assertion, the unlock, and
        // the device registration before the callback navigation, and a loaded
        // CI runner stretches each of them.
        let (field, value, redirect) = tokio::time::timeout(Duration::from_secs(60), delivered)
            .await
            .context("the page never delivered an authorization")??;
        assert_eq!(field, "authorize", "approving must deliver a grant");

        // What arrived is what the CLI decodes: base64 over a payload
        // carrying the delegation (whose signed meta names the sync
        // endpoint), the fallback remote for older CLIs, and the exact
        // service attachment needed for a crash-safe CLI activation.
        let decoded = base64::engine::general_purpose::STANDARD.decode(&value)?;
        let payload: serde_json::Value = serde_json::from_slice(&decoded)?;
        for field in ["delegationHex", "remote", "attachmentId"] {
            assert!(
                payload
                    .get(field)
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|value| !value.is_empty()),
                "the authorization must carry {field}: {payload}"
            );
        }
        // The CLI sends the browser back to where the page asked, with the
        // outcome added; "device connected" names the device although the
        // request's own parameters are gone.
        let landing = redirect.context("the page never said where to come back to")?;
        let mut landing = env.tonk_web.join(&landing)?;
        assert_eq!(landing.path(), "/settings/link");
        landing.query_pairs_mut().append_pair("link", "ok");
        goto(&driver, landing.as_str()).await?;
        enter_hub(&driver).await?;
        wait_for_text(&driver, "[data-link-connected-name]", "Work laptop").await?;

        // A browser left running keeps writing its profile while the
        // workspace is being removed — the "Directory not empty"
        // teardown race every other test avoids by quitting.
        driver.quit().await?;
        Ok(())
    }

    /// A passkey prompt cancelled on `allow whole account` leaves the device
    /// task page where it was: the request stays, with the mock's refusal
    /// (gooey task-page.html, the device step's cancel) above its buttons,
    /// and the hub's settings never show through.
    #[dialog_common::test]
    async fn it_keeps_the_device_task_page_when_the_passkey_is_refused(
        env: TestEnvironment,
    ) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, EMAIL).await?;

        let (callback, mut delivered) = waiting_cli().await?;
        let mut url = env.tonk_web.join("settings/link")?;
        url.query_pairs_mut()
            .append_pair(
                "audience",
                "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK",
            )
            .append_pair("callback", &callback)
            .append_pair("name", "Work laptop");
        goto(&driver, url.as_str()).await?;
        enter_hub(&driver).await?;
        wait_for_displayed(&driver, "account-settings [data-pane=\"link\"]").await?;

        // The passkey is asked for in the top page; refuse it there, as a
        // cancelled prompt does.
        driver.enter_default_frame().await?;
        driver
            .execute(
                r#"Object.defineProperty(navigator.credentials, "get", {
                     configurable: true,
                     value: () => Promise.reject(new DOMException(
                       "controlled passkey rejection", "NotAllowedError"))
                   });"#,
                Vec::new(),
            )
            .await?;
        enter_hub(&driver).await?;
        click(&driver, "[data-link-approve]").await?;
        wait_for_text_containing(
            &driver,
            "[data-link-error]",
            "The passkey prompt was cancelled. Try again when you’re ready.",
        )
        .await?;
        // Long enough for anything the refusal sets off to land.
        tokio::time::sleep(Duration::from_secs(2)).await;

        let page = driver
            .execute(
                r#"const settings = document.querySelector('account-settings');
                   const pane = settings?.querySelector('[data-pane="link"]');
                   const style = pane && getComputedStyle(pane);
                   const ask = pane?.querySelector('[data-link-step="ask"]');
                   return {
                     pane: settings?.getAttribute('data-pane') ?? null,
                     linking: settings?.getAttribute('data-linking') ?? null,
                     path: window.tonk?.context?.path ?? null,
                     search: window.tonk?.context?.search ?? null,
                     shown: !!pane && !pane.hidden && style.display !== 'none',
                     fixed: style?.position === 'fixed',
                     ask: !!ask && !ask.hidden,
                     device: pane?.querySelector('[data-link-name]')?.textContent ?? null,
                   };"#,
                Vec::new(),
            )
            .await?;
        let page = page.json();
        anyhow::ensure!(
            page["pane"] == "link"
                && page["shown"] == true
                && page["fixed"] == true
                && page["ask"] == true
                && page["device"] == "Work laptop",
            "the device task page stays over the hub after a refused passkey: {page}"
        );
        assert!(
            matches!(
                delivered.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ),
            "a refused passkey must not deliver anything"
        );

        driver.quit().await?;
        Ok(())
    }

    /// Declining tells the waiting process, rather than leaving it to time
    /// out on a decision the user already made.
    #[dialog_common::test]
    async fn it_declines_a_waiting_cli_from_the_browser(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, EMAIL).await?;

        let (callback, delivered) = waiting_cli().await?;
        let mut url = env.tonk_web.join("settings/link")?;
        url.query_pairs_mut()
            .append_pair(
                "audience",
                "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK",
            )
            .append_pair("callback", &callback);
        goto(&driver, url.as_str()).await?;

        enter_hub(&driver).await?;
        wait_for_displayed(&driver, "account-settings [data-pane=\"link\"]").await?;
        click(&driver, "[data-link-decline]").await?;

        let (field, _, _) = tokio::time::timeout(Duration::from_secs(60), delivered)
            .await
            .context("cancelling never reached the waiting process")??;
        assert_eq!(
            field, "deny",
            "cancelling must report a denial, not leave the CLI waiting"
        );
        // See the authorize variant: an unquit browser races workspace
        // removal with its profile writes.
        driver.quit().await?;
        Ok(())
    }

    /// Push the space at `key` until its remote accepts it. The service
    /// takes a push only for a space provisioned there, so acceptance is
    /// the proof the space is provided where it syncs.
    async fn push_until_accepted(driver: &WebDriver, key: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let pushed = post_json(
                driver,
                &format!("/api/repository/{key}/branch/main/sync/push"),
                serde_json::json!({}),
            )
            .await?;
            if pushed["status"]
                .as_u64()
                .is_some_and(|status| (200..300).contains(&status))
            {
                return Ok(());
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the space {key} was never accepted where it syncs: {pushed}"
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Sign the sibling deployment in through `home`, the way a person
    /// does: Option on its "add an account", name `home` in the dialog that
    /// asks which Tonk, approve on `home` with its passkey, and come back to
    /// the sibling's Hub. Reports the pane's status and the browser log when
    /// the sibling never comes back signed in.
    async fn sign_in_through(driver: &WebDriver, env: &TestEnvironment, home: &str) -> Result<()> {
        let here = env.sibling_web();
        let here_origin = here.origin().ascii_serialization();
        // Option on "add an account" asks which Tonk holds the account.
        goto(driver, here.as_str()).await?;
        enter_hub(driver).await?;
        // Pressed once the bar is live and the cell offers to add an
        // account: before that, the link is the bare page's `/settings`
        // and nothing yet hears Option.
        let trigger = wait_for_displayed(
            driver,
            "hub-bar:defined [data-account-trigger][href=\"/account\"]",
        )
        .await?;
        driver
            .action_chain()
            .key_down(Key::Alt)
            .click_element(&trigger)
            .key_up(Key::Alt)
            .perform()
            .await?;
        driver.enter_default_frame().await?;
        let field = wait_for_displayed(driver, "#tonk-register #tonk-register-via").await?;
        field.send_keys(home).await?;
        click(driver, "#tonk-register #tonk-register-action").await?;

        // The deployment holding the account presents the connection approval.
        await_url_containing(driver, &format!("{home}/settings/link?")).await?;
        enter_hub(driver).await?;
        wait_for_displayed(driver, "account-settings [data-pane=\"link\"]").await?;
        // One step: the click asks for the passkey, with no screen between.
        click(driver, "[data-link-approve]").await?;

        // Back on the asking origin, at home and signed in.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        loop {
            driver.enter_default_frame().await?;
            let url = driver.current_url().await?;
            if url.origin().ascii_serialization() == here_origin && url.path() == "/" {
                break;
            }
            anyhow::ensure!(
                driver.find(By::Css("#tonk-custody-consent")).await.is_err(),
                "approving put a second passkey screen up instead of asking on the click: {}",
                custody_consent_diagnostic(driver).await
            );
            if tokio::time::Instant::now() >= deadline {
                dump_browser_log(driver, env).await;
                // What the page said last: its status row carries the
                // worker's refusal when finishing failed.
                let said = async {
                    enter_hub(driver).await?;
                    let settings = element(driver, "account-settings").await?;
                    let pane = settings.attr("data-pane").await?;
                    let status = element(driver, "account-settings [data-ceremony-status]")
                        .await?
                        .prop("textContent")
                        .await?;
                    driver.enter_default_frame().await?;
                    Ok::<_, anyhow::Error>(format!("pane {pane:?}, status {status:?}"))
                }
                .await
                .unwrap_or_else(|error| format!("its state is unreadable: {error}"));
                anyhow::bail!(
                    "the asking origin never came back signed in; the page is at {url}, {said}"
                );
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Ok(())
    }

    /// Option after a plain "add an account": the email ceremony the plain
    /// click raised, left suspended by going back to the spaces, gives way
    /// to the one asking which Tonk instead of coming back.
    #[dialog_common::test]
    async fn it_asks_which_tonk_after_a_plain_add_an_account(env: TestEnvironment) -> Result<()> {
        let driver = driver_with_prf(&env).await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        enter_hub(&driver).await?;
        let cell = "hub-bar:defined [data-account-trigger][href=\"/account\"]";
        wait_for_displayed(&driver, cell).await?.click().await?;
        driver.enter_default_frame().await?;
        wait_for_displayed(&driver, "#tonk-register #tonk-register-email").await?;

        // Back to the spaces: the ceremony is suspended, not closed.
        driver.back().await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while driver.current_url().await?.path() != "/"
            || driver
                .execute(
                    "return !!document.querySelector('#tonk-register')?.open",
                    Vec::new(),
                )
                .await?
                .json()
                .as_bool()
                == Some(true)
        {
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "going back did not suspend the ceremony"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        enter_hub(&driver).await?;
        let trigger = wait_for_displayed(&driver, cell).await?;
        driver
            .action_chain()
            .key_down(Key::Alt)
            .click_element(&trigger)
            .key_up(Key::Alt)
            .perform()
            .await?;
        driver.enter_default_frame().await?;
        wait_for_displayed(&driver, "#tonk-register #tonk-register-via").await?;
        anyhow::ensure!(
            driver
                .find(By::Css("#tonk-register #tonk-register-email"))
                .await
                .is_err(),
            "the email face is still up beside the one asking which Tonk"
        );
        driver.quit().await?;
        Ok(())
    }

    /// Signing a browser in through another deployment, the browser's
    /// `tonk account login --via`, and then using it. A browser on a second
    /// deployment, which has never seen the account or its passkey, asks
    /// the deployment holding it; the person approves there with that
    /// passkey; and the asking origin comes back signed in to the same
    /// account. The account's name showing there proves it synced through
    /// the deployment that approved.
    ///
    /// Then a space made on the second deployment has to land at home: it
    /// is provisioned and pushed to the account's deployment, whose service
    /// is the only one holding the account, and the home device recovers it
    /// from there. The second deployment runs its own access service, so a
    /// call sent to it instead is refused rather than quietly served.
    #[dialog_common::test(sibling = true)]
    async fn it_signs_a_browser_in_through_another_deployment(env: TestEnvironment) -> Result<()> {
        const EMAIL: &str = "sign-in-via@example.com";
        const NAME: &str = "Via";
        const SPACE: &str = "Made elsewhere";

        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, EMAIL).await?;
        let home = env.tonk_web.origin().ascii_serialization();
        let root = successful_body(
            "the account's root",
            &get_json(&driver, "/api/identity/root").await?,
        )["rootDid"]
            .as_str()
            .context("root DID missing")?
            .to_owned();
        successful_body(
            "name the account",
            &post_json(
                &driver,
                "/api/account/display-name",
                serde_json::json!({ "name": NAME }),
            )
            .await?,
        );
        successful_body(
            "publish the account name",
            &post_json(&driver, "/api/sync", serde_json::json!({})).await?,
        );

        sign_in_through(&driver, &env, &home).await?;
        let here = env.sibling_web();
        let here_origin = here.origin().ascii_serialization();
        let installed = get_json(&driver, "/api/identity/root").await?;
        assert_eq!(
            successful_body("the installed root", &installed)["rootDid"],
            root.as_str(),
            "the asking origin holds a grant from the account that approved"
        );

        // A space made the moment the page lands. Its seed is sealed to the
        // account's key, which this origin can only learn from the account
        // itself, having no passkey to derive it from: the sign-in pulls
        // the account before landing, or this asks for a passkey that can
        // never answer here. And it syncs with the account's deployment.
        let key = create_space_awaiting_remote(&driver, SPACE, true).await?;
        let info = get_json(&driver, &format!("/api/repository/{key}")).await?;
        let info = successful_body("read the new space", &info);
        let remote = info["remote"]["origin"].to_string();
        assert!(
            remote.contains(env.tonk_web.join("ucan/")?.as_str()) && !remote.contains(&here_origin),
            "the space syncs with the deployment holding the account: {info}"
        );
        push_until_accepted(&driver, &key).await?;
        // Making the space opened it; the account's name is on the Hub.
        await_account_name(&driver, NAME).await?;
        goto(&driver, here.as_str()).await?;
        enter_hub(&driver).await?;
        wait_for_text(&driver, "[data-account-label]", NAME).await?;
        driver.enter_default_frame().await?;

        // And the account's own device, on its deployment, finds it. In a
        // tab of its own: this one stays open so its worker keeps running
        // until the account branch carrying the space has gone out, since
        // a sync poke schedules work rather than finishing it.
        let elsewhere = driver.window().await?;
        let home_tab = driver.new_tab().await?;
        driver.switch_to_window(home_tab.clone()).await?;
        goto(&driver, env.tonk_web.as_str()).await?;
        wait_for_service_worker(&driver).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        let mut restored = get_json(&driver, &format!("/api/repository/{key}")).await?;
        while restored["status"].as_u64() != Some(200) {
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the home device never found the space made on the other deployment: {restored}"
            );
            driver.switch_to_window(elsewhere.clone()).await?;
            let _ = post_json(&driver, "/api/sync", serde_json::json!({})).await;
            driver.switch_to_window(home_tab.clone()).await?;
            let _ = post_json(&driver, "/api/sync", serde_json::json!({})).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            restored = get_json(&driver, &format!("/api/repository/{key}")).await?;
        }
        let pulled = post_json(
            &driver,
            &format!("/api/repository/{key}/branch/main/sync/pull"),
            serde_json::json!({}),
        )
        .await?;
        successful_body("pull the space at home", &pulled);
        let hydrated = get_json(&driver, &format!("/api/repository/{key}")).await?;
        assert_eq!(
            successful_body("load the space at home", &hydrated)["label"],
            SPACE
        );
        driver.quit().await?;
        Ok(())
    }

    async fn choose_browser_space(driver: &WebDriver, key: &str) -> Result<()> {
        anyhow::ensure!(
            !space_keys(driver).await?.iter().any(|listed| listed == key),
            "sign-in transferred {key} before a selection"
        );
        enter_hub(driver).await?;
        let selector = format!("[data-browser-add='{key}']");
        wait_for_displayed(driver, &selector).await?;
        click(driver, &selector).await?;
        wait_for_absent(driver, &selector).await?;
        driver.enter_default_frame().await?;
        Ok(())
    }

    /// Signing in through another deployment on a browser that has work
    /// of its own, to an account that has spaces of its own. Neither side
    /// is lost: the account's space shows up on the browser that just
    /// signed in, and the space that browser made before signing in moves
    /// under the account, syncing with and accepted by the account's
    /// deployment, rather than being left behind or discarded.
    #[dialog_common::test(sibling = true)]
    async fn it_keeps_both_sides_spaces_when_signing_in_through_another_deployment(
        env: TestEnvironment,
    ) -> Result<()> {
        const EMAIL: &str = "sign-in-via-both@example.com";
        const AT_HOME: &str = "Made at home";
        const BEFORE: &str = "Made before signing in";

        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, EMAIL).await?;
        let home = env.tonk_web.origin().ascii_serialization();
        let at_home = create_space_awaiting_remote(&driver, AT_HOME, true).await?;
        push_until_accepted(&driver, &at_home).await?;
        successful_body(
            "publish the account",
            &post_json(&driver, "/api/sync", serde_json::json!({})).await?,
        );

        // Work of its own on the second deployment, before anyone signs in.
        let here = env.sibling_web();
        goto(&driver, here.as_str()).await?;
        wait_for_service_worker(&driver).await?;
        let before = create_space(&driver, BEFORE).await?;

        sign_in_through(&driver, &env, &home).await?;

        choose_browser_space(&driver, &before).await?;
        let listed = space_keys(&driver).await?;
        assert!(
            listed.contains(&before),
            "signing in discarded the space made before it: {listed:?}"
        );
        // Moved under the account: it now syncs with the account's
        // deployment, which accepts it.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        loop {
            let info = get_json(&driver, &format!("/api/repository/{before}")).await?;
            let info = successful_body("read the space made before signing in", &info);
            let remote = info["remote"]["origin"].to_string();
            if remote.contains(env.tonk_web.join("ucan/")?.as_str()) {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the space made before signing in never moved to the account's deployment: {info}"
            );
            let _ = post_json(&driver, "/api/sync", serde_json::json!({})).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        push_until_accepted(&driver, &before).await?;
        let kept = get_json(&driver, &format!("/api/repository/{before}")).await?;
        assert_eq!(
            successful_body("load the space made before signing in", &kept)["label"],
            BEFORE
        );

        // And the account's own space shows up here.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        let mut found = get_json(&driver, &format!("/api/repository/{at_home}")).await?;
        while found["status"].as_u64().is_none_or(|status| status != 200) {
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the account's space never showed up after signing in: {found}; listed {:?}",
                space_keys(&driver).await.unwrap_or_default()
            );
            let _ = post_json(&driver, "/api/sync", serde_json::json!({})).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            found = get_json(&driver, &format!("/api/repository/{at_home}")).await?;
        }
        let pulled = post_json(
            &driver,
            &format!("/api/repository/{at_home}/branch/main/sync/pull"),
            serde_json::json!({}),
        )
        .await?;
        successful_body("pull the account's space", &pulled);
        let hydrated = get_json(&driver, &format!("/api/repository/{at_home}")).await?;
        assert_eq!(
            successful_body("load the account's space", &hydrated)["label"],
            AT_HOME
        );
        assert!(
            space_keys(&driver).await?.contains(&at_home),
            "the account's space is not listed on the Hub"
        );
        driver.quit().await?;
        Ok(())
    }

    /// Signing back in through another deployment, after signing out there,
    /// returns the browser to the branch the account kept. The page that
    /// asked lands there too: it loads afresh rather than routing, since a
    /// document still bound to the signed-out profile has every request
    /// refused, and the account's spaces show at once. A space made while
    /// signed out came before the sign-in, so it joins the account: listed
    /// beside the account's own, syncing with and accepted by the account's
    /// deployment, and no empty signed-out workspace is left behind.
    #[dialog_common::test(sibling = true)]
    async fn it_lands_on_the_account_when_signing_back_in_through_another_deployment(
        env: TestEnvironment,
    ) -> Result<()> {
        const EMAIL: &str = "sign-in-via-again@example.com";
        const KEPT: &str = "Kept by the account";
        const MADE: &str = "Made while signed out";

        let driver = driver_with_prf(&env).await?;
        sign_up(&driver, &env, EMAIL).await?;
        let home = env.tonk_web.origin().ascii_serialization();
        sign_in_through(&driver, &env, &home).await?;
        let kept = create_space_awaiting_remote(&driver, KEPT, true).await?;

        let here = env.sibling_web();
        goto(&driver, here.join("settings")?.as_str()).await?;
        enter_hub(&driver).await?;
        click(&driver, "[data-sign-out-open]").await?;
        driver.enter_default_frame().await?;
        let before_sign_out = driver
            .execute("return performance.timeOrigin", Vec::new())
            .await?
            .json()
            .clone();
        enter_hub(&driver).await?;
        click(&driver, "[data-sign-out-submit]").await?;
        wait_for_top_reload(&driver, &before_sign_out, "sign-out").await?;
        let made = create_space(&driver, MADE).await?;

        sign_in_through(&driver, &env, &home).await?;
        choose_browser_space(&driver, &made).await?;
        // The page it landed on, without a reload by the test.
        let landed = get_json(&driver, "/api/profile").await?;
        let listed: Vec<String> =
            successful_body("the Hub after signing back in", &landed)["space"]
                .as_array()
                .map(|spaces| {
                    spaces
                        .iter()
                        .filter_map(|space| space["key"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
        assert!(
            listed.contains(&kept),
            "signing back in did not land on the account's spaces: {listed:?}"
        );
        assert!(
            listed.contains(&made),
            "the space made while signed out did not join the account: {listed:?}"
        );

        // Under the account: it syncs with the account's deployment, which
        // accepts it.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        loop {
            let info = get_json(&driver, &format!("/api/repository/{made}")).await?;
            let info = successful_body("read the space made while signed out", &info);
            let remote = info["remote"]["origin"].to_string();
            if remote.contains(env.tonk_web.join("ucan/")?.as_str()) {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                dump_browser_log(&driver, &env).await;
                anyhow::bail!(
                    "the space made while signed out never moved to the account's deployment: {info}"
                );
            }
            let _ = post_json(&driver, "/api/sync", serde_json::json!({})).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        push_until_accepted(&driver, &made).await?;

        // Nothing is left on a signed-out workspace to switch back to.
        let roster = get_json(&driver, "/api/profiles").await?;
        let roster = successful_body("profiles after signing back in", &roster).clone();
        let others: Vec<_> = roster["profiles"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|entry| entry["active"].as_bool() != Some(true))
            .collect();
        assert!(
            others.is_empty(),
            "an emptied signed-out workspace is still listed: {others:?}"
        );
        driver.quit().await?;
        Ok(())
    }

    /// Revocation as the user experiences it: a guest who claimed an
    /// invite loses access to the space when that invite is withdrawn.
    ///
    /// The property under test is the one that matters, and the one the
    /// account-service device list cannot show: after revocation the
    /// claimed credential no longer reaches storage. That runs the whole
    /// path, from minting the artifact through `/ucan/revoke` recording
    /// it to the chain walk refusing a chain that rests on it.
    #[dialog_common::test]
    async fn it_cuts_off_storage_access_when_an_invite_is_revoked(
        env: TestEnvironment,
    ) -> Result<()> {
        let owner = driver_with_prf(&env).await?;
        sign_up(&owner, &env, "owner@example.com").await?;

        let key = create_space_awaiting_remote(&owner, "Revocable Garden", true).await?;
        successful_body(
            "push space",
            &post_json(
                &owner,
                &format!("/api/repository/{key}/branch/main/sync/push"),
                serde_json::json!({}),
            )
            .await?,
        );

        let invited = post_json(
            &owner,
            &format!("/api/repository/{key}/invite"),
            serde_json::json!({ "baseUrl": env.tonk_web.join("join")? }),
        )
        .await?;
        let invite_url = successful_body("mint invite", &invited)["url"]
            .as_str()
            .context("invite response omitted its URL")?
            .to_string();
        // The mint answers a URL; the revocation target comes from the
        // invitation listing, which is where its CID is recorded.
        let listed = get_json(&owner, &format!("/api/repository/{key}/invites")).await?;
        let body = successful_body("list invites", &listed);
        let invite_cid = body
            .as_array()
            .and_then(|invites| invites.first())
            .and_then(|invite| invite["targetCid"].as_str())
            .with_context(|| {
                format!("invitation listing carried no target CID; listing was: {body}")
            })?
            .to_string();

        // A guest claims it and can reach the space.
        let guest = driver_with_prf(&env).await?;
        sign_up(&guest, &env, "guest@example.com").await?;
        successful_body(
            "visit invite",
            &post_json(
                &guest,
                "/api/profile/join",
                serde_json::json!({ "url": invite_url }),
            )
            .await?,
        );
        successful_body(
            "guest pulls before revocation",
            &post_json(
                &guest,
                &format!("/api/repository/{key}/branch/main/sync/pull"),
                serde_json::json!({}),
            )
            .await?,
        );

        // The guest writes something the owner can look for, and syncs it
        // up. This half proves the write path WORKS before revocation, so
        // its absence afterwards means something.
        //
        // Every earlier version of this test asserted on a status code
        // from `sync/pull` or `sync/push`. Both are vacuous: a replica
        // with nothing to fetch never presigns, and a replica with nothing
        // to send never uploads, so both answer 200 whether or not the
        // invite was revoked. The guest in those versions never wrote
        // anything at all, so the write path this test exists to check was
        // never exercised.
        let marker = "xyz.tonk.e2e/revocation";
        let after_description = "written after revocation";
        let declare = |description: &str| {
            format!(
                r#"attribute!: &before-revocation
  the:         {marker}
  as:          text
  description: {description}
"#
            )
        };

        let wrote = post_yaml(
            &guest,
            &format!("/api/repository/{key}/branch/main/evaluate"),
            &declare("revocation e2e marker"),
        )
        .await?;
        assert_eq!(
            wrote["status"].as_u64(),
            Some(200),
            "the guest must be able to write before revocation: {wrote}"
        );
        successful_body(
            "guest pushes its pre-revocation write",
            &post_json(
                &guest,
                &format!("/api/repository/{key}/branch/main/sync/push"),
                serde_json::json!({}),
            )
            .await?,
        );
        successful_body(
            "owner pulls the guest's pre-revocation write",
            &post_json(
                &owner,
                &format!("/api/repository/{key}/branch/main/sync/pull"),
                serde_json::json!({}),
            )
            .await?,
        );
        let owner_sees_before = owner_sees(&owner, &key, "before-revocation").await?
            && owner_sees_description(&owner, &key, marker, "revocation e2e marker").await?;
        assert!(
            owner_sees_before,
            "the guest's pre-revocation write must reach the owner, or the \
             post-revocation assertion below proves nothing"
        );

        // The owner withdraws the invite.
        successful_body(
            "revoke invite",
            &post_json(
                &owner,
                &format!("/api/repository/{key}/invites/{invite_cid}/revoke"),
                serde_json::json!({}),
            )
            .await?,
        );

        // Revoking commits on the owner's branch, and the owner pushes
        // it. The guest's watch, begun before the revocation, may still be
        // told of that head, but the guest's pull reads a head's root
        // before adopting it, and the service refuses that read: the
        // guest's head stays on what it holds, so it can still commit.
        // Pushed and waited on here rather than left to the owner's
        // background push, which the guest's write below used to race.
        successful_body(
            "owner pushes its revocation",
            &post_json(
                &owner,
                &format!("/api/repository/{key}/branch/main/sync/push"),
                serde_json::json!({}),
            )
            .await?,
        );
        tokio::time::sleep(Duration::from_secs(3)).await;

        // Now the same sequence must NOT reach the owner. Asserted on
        // CONTENT, not on a status code: the guest's worker may report a
        // successful push for an upload the access service refused, so
        // only the owner's view distinguishes a revoked invite from a
        // working one.
        //
        // The write rewrites the declaration the guest made while
        // connected. A replica that pulled by reference holds only the
        // leaves its own reads and writes touched, and a commit reads the
        // leaf its write lands in: a fresh declaration lands wherever its
        // hash falls, and when that leaf is not held the commit needs the
        // remote that has just refused this bearer. The description is
        // not part of the attribute's identity, so the rewrite stays in
        // the leaf this replica minted.
        let wrote_after = post_yaml(
            &guest,
            &format!("/api/repository/{key}/branch/main/evaluate"),
            &declare(after_description),
        )
        .await?;
        assert_eq!(
            wrote_after["status"].as_u64(),
            Some(200),
            "the guest still writes locally; revocation cuts off storage, \
             not the local branch: {wrote_after}"
        );

        // Polled: the index is eventually consistent by design, so give
        // the guest every chance to get its write through.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let _ = post_json(
                &guest,
                &format!("/api/repository/{key}/branch/main/sync/push"),
                serde_json::json!({}),
            )
            .await?;
            let _ = post_json(
                &owner,
                &format!("/api/repository/{key}/branch/main/sync/pull"),
                serde_json::json!({}),
            )
            .await?;
            assert!(
                !owner_sees_description(&owner, &key, marker, after_description).await?,
                "a revoked invite still reached storage: the owner can see \
                 the guest's post-revocation write"
            );
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        // The owner is unaffected: revoking one invite withdraws that
        // delegation, not the space.
        successful_body(
            "owner still reaches the space",
            &post_json(
                &owner,
                &format!("/api/repository/{key}/branch/main/sync/push"),
                serde_json::json!({}),
            )
            .await?,
        );

        guest.quit().await?;
        owner.quit().await?;
        Ok(())
    }

    /// What a page shows of a space, read where a person reads it: the
    /// bar's name and its half-filled observer's sync disc in the guest
    /// frame, its publication actions, and the absent-space wall. Each element is measured, so
    /// "shown" means laid out and not hidden, not merely present.
    async fn space_page_state(driver: &WebDriver) -> Result<serde_json::Value> {
        enter_guest(driver).await?;
        let state = driver
            .execute(
                r#"
                const shown = (element) => {
                    if (!element) return false;
                    const box = element.getBoundingClientRect();
                    const style = getComputedStyle(element);
                    return box.width > 0 && box.height > 0
                        && style.display !== 'none' && style.visibility !== 'hidden';
                };
                const bar = document.querySelector('tonk-fab');
                const root = bar?.shadowRoot;
                const wall = [...document.querySelectorAll('.space-private .fabb-task-title')]
                    .find((heading) => heading.textContent.includes('private'));
                return {
                    name: (root?.querySelector('.space .n')?.textContent || '').trim(),
                    observer: !!bar?.hasAttribute('data-observer'),
                    observing: shown(root?.querySelector('.fab .disc.observing')),
                    published: !!bar?.hasAttribute('data-published'),
                    publish: shown(root?.querySelector('.publish')),
                    unpublish: shown(root?.querySelector('.unpublish')),
                    share: shown(root?.querySelector('.share')),
                    home: shown(root?.querySelector('.home')),
                    private: shown(wall),
                };
                "#,
                Vec::new(),
            )
            .await
            .map(|value| value.json().clone());
        driver.enter_default_frame().await?;
        Ok(state?)
    }

    /// Poll [`space_page_state`] until `done` holds, or fail naming the
    /// last state seen.
    async fn await_space_page(
        driver: &WebDriver,
        what: &str,
        done: impl Fn(&serde_json::Value) -> bool,
    ) -> Result<serde_json::Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let state = space_page_state(driver)
                .await
                .unwrap_or(serde_json::Value::Null);
            if done(&state) {
                return Ok(state);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!("{what}: never happened; last state {state}"));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Press one of the bar's publication actions (`publish` or
    /// `unpublish`) once the bar shows it.
    async fn click_publication_action(driver: &WebDriver, action: &str) -> Result<()> {
        await_space_page(driver, &format!("the bar offers `{action}`"), |state| {
            state[action] == true
        })
        .await?;
        enter_guest(driver).await?;
        driver
            .execute(
                "document.querySelector('tonk-fab').shadowRoot.querySelector('.' + arguments[0]).click();",
                vec![serde_json::json!(action)],
            )
            .await?;
        driver.enter_default_frame().await?;
        Ok(())
    }

    /// Say `said` in the bar's command palette and run its top suggestion,
    /// as a person does: open the command line, type, wait for a
    /// suggestion that runs as it is, press Enter.
    async fn run_in_palette(driver: &WebDriver, said: &str) -> Result<()> {
        enter_guest(driver).await?;
        driver
            .execute(
                r#"
                const palette = document.querySelector('tonk-fab command-palette');
                if (!palette.closest('tonk-fab').hasAttribute('commanding')) palette.summon();
                palette.__input.value = arguments[0];
                palette.__input.dispatchEvent(new Event('input', { bubbles: true }));
                "#,
                vec![serde_json::json!(said)],
            )
            .await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut last;
        loop {
            last = driver
                .execute(
                    r#"
                    const palette = document.querySelector('tonk-fab command-palette');
                    return (palette.__proposals || []).map((proposal) => ({
                        text: (proposal.display || []).map((part) => part.text).join(' '),
                        runs: !!proposal.claim,
                    }));
                    "#,
                    Vec::new(),
                )
                .await?
                .json()
                .clone();
            let top = &last[0];
            if top["runs"] == true
                && top["text"]
                    .as_str()
                    .is_some_and(|text| text.starts_with(said))
            {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                driver.enter_default_frame().await?;
                return Err(anyhow!(
                    "the palette never offered {said:?} as runnable; it offered {last}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        driver
            .execute(
                r#"
                const palette = document.querySelector('tonk-fab command-palette');
                palette.__input.dispatchEvent(
                    new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
                "#,
                Vec::new(),
            )
            .await?;
        driver.enter_default_frame().await?;
        Ok(())
    }

    /// A published space opens for anyone from its address, as an
    /// observer, and an unpublished one does not.
    ///
    /// The whole path a person takes, asserted on what each one sees:
    /// the owner makes the space public from the bar; a visitor with no
    /// invite and no passkey opens `/space/{did}` and the page claims the
    /// space's public ticket, replicates the space, and shows it by name
    /// with its sync disc half filled (it observes, syncing nothing of its
    /// own) and no share link (a reader cannot mint one). The visitor opens
    /// the address percent-encoded, as a normalizing deployment redirects
    /// it. The owner, a member, never sees the observer's disc. Once the owner makes the space private again, from the
    /// command palette, the next visitor gets the private wall.
    #[dialog_common::test]
    async fn it_opens_a_published_space_to_a_visitor_as_an_observer(
        env: TestEnvironment,
    ) -> Result<()> {
        let owner = driver_with_prf(&env).await?;
        sign_up(&owner, &env, "publisher@example.com").await?;
        let key = create_space_awaiting_remote(&owner, "Open Garden", true).await?;
        // Open it directly rather than waiting on the creation's own
        // navigation: what is under test starts on the space's page.
        goto(&owner, env.tonk_web.join(&format!("space/{key}"))?.as_str()).await?;
        await_url_containing(&owner, &format!("/space/{key}")).await?;
        successful_body(
            "push space",
            &post_json(
                &owner,
                &format!("/api/repository/{key}/branch/main/sync/push"),
                serde_json::json!({}),
            )
            .await?,
        );
        let info = get_json(&owner, &format!("/api/repository/{key}")).await?;
        let subject = successful_body("read the space", &info)["subject"]
            .as_str()
            .context("the space has no subject")?
            .to_owned();

        open_space_actions(&owner).await?;
        click_publication_action(&owner, "publish").await?;
        // Pressing an action closes the menu; the stamp is what the click
        // changed, and the menu, reopened, offers the way back.
        let published = await_space_page(&owner, "the owner's bar knows it public", |state| {
            state["published"] == true
        })
        .await?;
        open_space_actions(&owner).await?;
        await_space_page(&owner, "the owner is offered to make it private", |state| {
            state["unpublish"] == true && state["publish"] == false
        })
        .await?;
        assert_eq!(
            published["observing"], false,
            "the owner is a member, not an observer: {published}"
        );

        // A visitor: a fresh browser, no account, no invite. Only the
        // space's address, which is the first page it loads, as following
        // a link would be.
        // Percent-encoded, as a deployment that normalizes paths (Cloudflare
        // redirects `/space/did:key:…` here) and most copied links carry it.
        let address = env
            .tonk_web
            .join(&format!("space/{}", urlencoding::encode(&subject)))?;
        assert!(address.as_str().contains("did%3Akey%3A"), "{address}");
        let visitor = env.blank_driver().await?;
        goto(&visitor, address.as_str()).await?;
        // Marks this document: a reload would replace it, and the mark
        // with it.
        visitor
            .execute("window.__tonkVisitorDocument = true;", Vec::new())
            .await?;
        let observed = await_space_page(&visitor, "the visitor sees the space", |state| {
            state["name"] == "Open Garden" && state["observing"] == true
        })
        .await?;
        assert_eq!(
            observed["private"], false,
            "a published space never shows its visitor the private wall: {observed}"
        );
        // And the space itself renders, not just the bar: its view mounted
        // while the space was absent, and once the join lands it has to
        // load the space in the same document, without a reload. The view's
        // frames are entered afresh while waiting, so a frame replaced
        // meanwhile is not searched after it is gone.
        wait_for_space_view_displayed(&visitor, ".blank-canvas")
            .await
            .context("the visitor's page renders the space itself")?;
        visitor.enter_default_frame().await?;
        let same_document = visitor
            .execute("return window.__tonkVisitorDocument === true;", Vec::new())
            .await?;
        assert_eq!(
            same_document.json().as_bool(),
            Some(true),
            "the visitor's page rendered the space by loading again"
        );
        visitor.enter_default_frame().await?;
        open_space_actions(&visitor).await?;
        // The menu is open (its home action shows), so what is missing from
        // it is left out, not merely folded away.
        let offered = await_space_page(&visitor, "the visitor's menu opens", |state| {
            state["home"] == true
        })
        .await?;
        assert_eq!(
            offered["share"], false,
            "an observer is not offered a share link it cannot mint: {offered}"
        );
        assert_eq!(
            offered["unpublish"], false,
            "an observer is not offered to make the space private: {offered}"
        );

        // The owner takes it back.
        // Made private again from the command palette, on the space's own
        // page: the palette names the space it is open on.
        run_in_palette(&owner, "make space private").await?;
        await_space_page(&owner, "the owner's bar knows it private", |state| {
            state["published"] == false
        })
        .await?;

        let latecomer = env.blank_driver().await?;
        goto(&latecomer, address.as_str()).await?;
        let refused =
            await_space_page(&latecomer, "the latecomer sees the private wall", |state| {
                state["private"] == true
            })
            .await?;
        assert_eq!(
            refused["observing"], false,
            "nothing opens for the latecomer: {refused}"
        );

        latecomer.quit().await?;
        visitor.quit().await?;
        owner.quit().await?;
        Ok(())
    }

    /// Link a second browser to an existing account the way a page from
    /// before the encryption key existed did: the account passkey signs
    /// this device in, and the root is stored WITHOUT the key. The
    /// account's virtual authenticator must already hold the passkey.
    ///
    /// Built on today's ceremony surface: `authorizeDevice` unlocks the
    /// account and mints the `account → device` grant (the ceremony
    /// `unlockWithPasskey` became), and the two worker saves replay what
    /// a legacy page persisted — the root save deliberately omitting the
    /// `encryptionKey` the modern path would carry. The credential id is
    /// read from the virtual authenticator over CDP: it is the value a
    /// legacy page had stored, and the custody relay later asserts
    /// against exactly that credential.
    async fn legacy_link(
        driver: &WebDriver,
        env: &TestEnvironment,
        authenticator_id: &str,
    ) -> Result<()> {
        let identify = get_json(driver, "/api/identify").await?;
        let device_did = successful_body("identify", &identify)["did"]
            .as_str()
            .context("identify omitted the device DID")?
            .to_string();

        use base64::Engine as _;
        let devtools = ChromeDevTools::new(driver.handle.clone());
        let held = devtools
            .execute_cdp_with_params(
                "WebAuthn.getCredentials",
                serde_json::json!({ "authenticatorId": authenticator_id }),
            )
            .await?;
        let credential_id = held["credentials"]
            .get(0)
            .and_then(|credential| credential["credentialId"].as_str())
            .context("the virtual authenticator holds no credential to link with")?;
        let credential_id = hex::encode(
            base64::engine::general_purpose::STANDARD
                .decode(credential_id)
                .context("CDP credential id is not base64")?,
        );

        // The identity bridge installs once the page's wasm is up, a
        // beat after the document loads.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let installed = driver
                .execute(
                    "return typeof window.tonkIdentity?.authorizeDevice === 'function';",
                    Vec::new(),
                )
                .await?;
            if installed.json().as_bool() == Some(true) {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the identity bridge never installed on the page"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let ceremony = driver
            .execute_async(
                r#"
                const done = arguments[arguments.length - 1];
                const [deviceDid] = arguments;
                window.tonkIdentity.authorizeDevice({
                    deviceDid,
                    remote: `${window.location.origin}/ucan/`,
                    endpoint: `${window.location.origin}/ucan/`,
                }).then(authorized => done({ authorized }))
                    .catch(error => done({ error: String(error) }));
                "#,
                vec![serde_json::json!(device_did)],
            )
            .await?
            .json()
            .clone();
        anyhow::ensure!(
            ceremony.get("error").is_none(),
            "legacy link ceremony failed: {ceremony}"
        );
        let authorized = &ceremony["authorized"];

        let saved = post_json(
            driver,
            "/api/identity/root",
            serde_json::json!({
                "credentialId": credential_id,
                "delegationHex": authorized["delegationHex"],
            }),
        )
        .await?;
        successful_body("legacy root save", &saved);
        let attached = post_json(
            driver,
            "/api/account/attach",
            serde_json::json!({
                "provider": env.tonk_web.join("ucan/")?,
                "rootDid": authorized["rootDid"],
                "credentialId": credential_id,
                "delegationHex": authorized["delegationHex"],
                "remote": env.tonk_web.join("ucan/")?,
                "initializeName": false,
            }),
        )
        .await?;
        successful_body("legacy attach", &attached);
        Ok(())
    }

    /// Poll a JSON GET until `accept` says the body is what we wait for.
    async fn poll_json(
        driver: &WebDriver,
        path: &str,
        what: &str,
        accept: impl Fn(&serde_json::Value) -> bool,
    ) -> Result<serde_json::Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let response = get_json(driver, path).await?;
            if response.get("error").is_none() && accept(&response["body"]) {
                return Ok(response["body"].clone());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!("timed out waiting for {what}: {response}"));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// A device linked before the account published an encryption key
    /// still takes a new space into the account's custody: the space's key
    /// is sealed to the account's own DID, so nothing asks the page for a
    /// passkey assertion to learn a key first.
    #[dialog_common::test]
    async fn it_takes_a_new_space_into_custody_on_a_device_linked_without_a_key(
        env: TestEnvironment,
    ) -> Result<()> {
        let (creator, authenticator) = driver_with_prf_authenticator(&env).await?;
        sign_up(&creator, &env, EMAIL).await?;
        // A second device on the same account, in the same session so the
        // virtual authenticator still holds the passkey: "Add account"
        // rotates the worker onto a fresh profile with no root of its own,
        // which is exactly what a new browser is.
        let added = post_json(&creator, "/api/profiles/add", serde_json::json!({})).await?;
        successful_body("add profile", &added);
        goto(&creator, env.tonk_web.as_str()).await?;
        legacy_link(&creator, &env, &authenticator).await?;

        let root = get_json(&creator, "/api/identity/root").await?;
        let root = successful_body("root status", &root);
        assert_eq!(root["status"], "ready");
        assert!(
            root.get("encryptionKey").is_none(),
            "a legacy link records no key: {root}"
        );

        // Create through the profile branch, the way the FAB does: a
        // transient the worker runs post-commit, with this page as the
        // originating client the worker can ask.
        let branch = active_branch(&creator).await?;
        let created = post_json(
            &creator,
            &format!("/api/repository/profile:tonk/branch/{branch}/transact"),
            serde_json::json!({
                "claims": [{
                    "op": "assert",
                    "application": {
                        "predicate": {
                            "kind": "transient",
                            "concept": {
                                "description": "A request to create a new space from the wizard form.",
                                "with": {
                                    "name":   { "the": "xyz.tonk.command.create-space/name", "as": "Text" },
                                    "remote": { "the": "xyz.tonk.command.create-space/remote", "as": "Text" }
                                }
                            }
                        },
                        "parameters": {
                            "name": "Custodied After Assertion",
                            "remote": env.tonk_web.join("ucan/")?
                        }
                    }
                }]
            }),
        )
        .await?;
        successful_body("create space command", &created);

        // Custody needs no key the device lacks, so the create completes
        // without raising the passkey card.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let key = loop {
            anyhow::ensure!(
                creator
                    .find(By::Css("#tonk-custody-continue"))
                    .await
                    .is_err(),
                "the create asked the page for a passkey assertion"
            );
            if let Ok(profile) = get_json(&creator, "/api/profile").await
                && profile.get("error").is_none()
                && let Some(key) = profile["body"]["space"]
                    .as_array()
                    .and_then(|spaces| spaces.first())
                    .and_then(|space| space["key"].as_str())
            {
                break key.to_string();
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the create never recorded a space"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        };

        // The new space's key is held for the account: a principal row
        // naming the space, whose `seed` points at the sealed message
        // carrying its key, whose `to` is the account's root DID. The
        // facts follow the create, so poll for them rather than assert on
        // the first read.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut sealed: Vec<serde_json::Value> = Vec::new();
        let recipient = loop {
            let principals = post_json(
                &creator,
                &format!("/api/repository/profile:tonk/branch/{branch}/query"),
                serde_json::json!({
                    "terms": {
                        "this": { "?": { "name": "this" } },
                        "seed": { "?": { "name": "seed" } }
                    },
                    "predicate": {
                        "with": {
                            "seed": { "the": "dialog.secret/seed", "cardinality": "one", "as": "Entity" }
                        }
                    }
                }),
            )
            .await?;
            let principals = principals["body"].as_array().cloned().unwrap_or_default();
            let seed = principals.iter().find_map(|row| {
                let subject = row["fields"]["this"].as_str().unwrap_or_default();
                let seed = row["fields"]["seed"].as_str().unwrap_or_default();
                (subject.ends_with(&key) && !seed.is_empty()).then(|| seed.to_string())
            });
            if let Some(seed) = seed {
                let messages = post_json(
                    &creator,
                    &format!("/api/repository/profile:tonk/branch/{branch}/query"),
                    serde_json::json!({
                        "terms": {
                            "this": { "?": { "name": "this" } },
                            "to": { "?": { "name": "to" } }
                        },
                        "predicate": {
                            "with": {
                                "to": { "the": "dialog.secret/to", "cardinality": "one", "as": "Entity" }
                            }
                        }
                    }),
                )
                .await?;
                let messages = messages["body"].as_array().cloned().unwrap_or_default();
                sealed = messages.clone();
                if let Some(sealed_to) = messages.iter().find_map(|row| {
                    let envelope = row["fields"]["this"].as_str().unwrap_or_default();
                    let sealed_to = row["fields"]["to"].as_str().unwrap_or_default();
                    (envelope == seed && !sealed_to.is_empty()).then(|| sealed_to.to_string())
                }) {
                    break sealed_to;
                }
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the new space's seed was never custodied: principals={principals:?} sealed={sealed:?}"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        assert_eq!(
            recipient,
            root["rootDid"]
                .as_str()
                .context("root status omitted rootDid")?,
            "the space's key is held for the account"
        );

        creator.quit().await?;
        Ok(())
    }
}
