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
| to diagnose a failure the first things needed are the git commit of the deployed build and which service worker was active | opinion | maintainer, 2026-11-30 | - |
| the deployed build's git commit cannot be recovered from what a browser holds | fact | build identity is content hashes only (`stamp-service-worker.sh:354`); nothing maps a hash to a commit | holds |
| Eileen ran a build older than the fix for a pull that adopted a new root without replicating its blocks, which left the loading screen | hypothesis (maintainer's) | confirmed by her build and the fix's deploy time, or by a log line from that pull; refuted if her build already had the fix | open, her reports not found yet |
| loading screens have several independent causes, some fixed and some not | fact | tonk-team: BUG-210 (rendered space falls back to the pulse, done), BUG-216 (worker boot waits on remote work, then the watchdog reloads, done), BUG-213 (pull moves the head before the new head is ready, in progress), BUG-215 (remote block fetches have no timeout, todo), BUG-211, BUG-212 | holds |
| failures people report follow a transition: "it worked, then it stopped" | opinion | maintainer, 2026-11-30, from what people say | - |
| service-worker updates and pulls are the transitions that most often precede a failure | hypothesis | confirmed if most diagnosed cases had one of the two in the minutes before; needs a record of transitions to test | open |
| a snapshot taken after the failure cannot show the transition that caused it | hypothesis | follows if the previous one holds; refuted by a case diagnosed from a snapshot alone | open |
| the logs give an agent material to guess from, not state to reproduce from | opinion | maintainer, 2026-11-30 | - |
| a failure such as the pull-adopted-root one can be reproduced from content-free identifiers (build, revisions, root hashes, which blocks were missing, timings), without the person's facts | hypothesis | confirmed if the pull case can be rebuilt in a test from those alone; refuted if it needs the data itself | open |
