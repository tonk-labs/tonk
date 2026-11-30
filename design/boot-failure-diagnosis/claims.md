# Claims: boot failure diagnosis

| claim | kind | backing | status |
|---|---|---|---|
| people see a loader or black screen that does not recover | hypothesis (reported, not yet observed by us) | confirmed by one report with build, surface and time, or a reproduction | open |
| nobody can diagnose these cases today | opinion | maintainer, 2026-11-30 | - |
| the console is too noisy to get insight from | opinion | maintainer, 2026-11-30; supported by `rust/tonk-ui/assets/service_worker.js` logging every request ("a sync's worth of request lines runs to thousands") | - |
| `/doctor` runs without UI Wasm or a ready worker and copies a debug bundle | fact | `rust/tonk-ui/assets/doctor.mjs`, `rust/tonk-ui/index.html:30`, `plan/doctor.md` | holds |
| the doctor bundle holds the last 200 of up to 5000 worker log lines, no page console, no server logs | fact | `rust/tonk-ui/assets/doctor.mjs:40,51`, `service_worker.js` `LOG_RING_CAPACITY` | holds |
| the worker log ring is in memory and is lost when the worker restarts | fact | `rust/tonk-ui/assets/doctor.mjs:51` | holds |
| the build is identified by content hashes, with no git commit | fact | `rust/tonk-ui/scripts/stamp-service-worker.sh:354`; no git reference in the stamp | holds |
| a UI Wasm panic reports only its source location to PostHog | fact | `rust/tonk-ui/src/analytics.rs:159` | holds |
| raw error messages are never sent to analytics | fact (a commitment) | `docs/telemetry.md`, "What is never sent" | holds |
| the boot watchdog reloads once after 30 s with no sign of life, then shows a failure line | fact | `rust/tonk-ui/index.html:1041-1160` | holds |
| the watchdog's silent reload erases the page console of the failed boot, so whoever looks afterwards sees a fresh boot | hypothesis | confirmed if a forced stall (block the Wasm fetch) leaves no trace of the first attempt after reload; refuted if the first attempt's evidence survives | open |
| a "black screen" is the app having mounted `<tonk-site>` (which hides the boot shell) and then rendering nothing, unlike the loader, which is the shell still waiting | hypothesis | confirmed if a black-screen case has `<tonk-site>` in the DOM; refuted if it has `#tonk-boot` visible | open |
| nobody who reported these cases used `/doctor` | fact | maintainer, 2026-11-30 | holds |
| opening `/doctor` is a new navigation, so the failing page and its in-page state are gone by the time it runs | fact | `/doctor` is a separate top-level route (`rust/tonk-ui/index.html:30`); a navigation discards the previous document | holds |
| a diagnostic the person has to know about and go looking for will not be used | opinion | maintainer, 2026-11-30; consistent with no report ever using `/doctor` | - |
| what `/doctor` captures would not explain these failures even if it were used | opinion | maintainer, 2026-11-30. Untested: no failure has been looked at through it. Becomes a hypothesis once we name what a report must contain and check the bundle against it | - |
