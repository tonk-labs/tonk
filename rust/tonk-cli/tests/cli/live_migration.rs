//! End-to-end check of the paths the dialog migration rewrote.
//!
//! A real space on real storage: the standard library seeds at repo
//! creation, a rule installs and fires at commit time through dialog's
//! native induction, and the command that triggered it leaves no trace.
//! This is the headless equivalent of clicking through a running
//! instance — the whole chain, not a unit of it.

use crate::common;
use anyhow::Result;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use wasm_bindgen_test::wasm_bindgen_test_configure;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
wasm_bindgen_test_configure!(run_in_browser);

/// The standard library seeds, a native rule fires on a transient
/// command, and the derived fact is durable while the command itself is
/// swept.
#[dialog_common::test]
async fn it_seeds_installs_a_rule_and_fires_it_on_a_command() -> Result<()> {
    let test = common::TestSite::new().await?;

    // A command, the concept a rule derives from it, and the rule.
    test.eval_inline(
        r#"
(concept :check/ping :the live.check/ping :as {:tag text})
(concept :check/pong :the live.check/pong :as text)
(induce {:when   #{(?this :check/ping! {:tag ?tag})}
         :assert #{(?this :check/pong ?tag)}})
"#,
    )
    .await?;

    // Send the command; the commit fires the rule.
    test.eval_inline(r#"(assert (check:hello :check/ping! {:tag "hi"}))"#)
        .await?;

    // What it concludes is stored...
    let pong = test
        .eval_inline("(select (?this :check/pong ?tag))")
        .await?;
    assert!(
        pong.stdout.contains(r#"(check:hello :check/pong "hi")"#),
        "the rule must store a pong for the ping; saw:\n{}",
        pong.stdout
    );

    // ...and the command itself was swept, never committed.
    let ping = test
        .eval_inline("(select (?this :check/ping! {:tag ?tag}))")
        .await?;
    assert!(
        ping.response.matches_after[0].results.is_empty(),
        "a command must not outlive the commit that sent it; saw:\n{}",
        ping.stdout
    );

    Ok(())
}

/// Range predicates select real rows on real storage.
///
/// Four counters are written, and a rule bounded by `>` and `<=` derives an
/// alert for exactly the ones inside the interval.
#[dialog_common::test]
async fn it_selects_rows_with_range_predicates() -> Result<()> {
    let test = common::TestSite::new().await?;

    test.eval_inline(
        r#"
(concept :counter/count :the live.check/counter-count :as natural)
(concept :alert/count :the live.check/alert-count :as natural)
(rule (deduce (?this :alert/count ?count))
  (?this :counter/count ?count)
  (?count > 1)
  (?count <= 100))
(assert (counter:low :counter/count 1))
(assert (counter:mid :counter/count 10))
(assert (counter:high :counter/count 100))
(assert (counter:over :counter/count 101))
"#,
    )
    .await?;

    let alerts = test
        .eval_inline("(select (?this :alert/count ?count))")
        .await?;
    let mut found: Vec<_> = alerts.response.matches_after[0]
        .results
        .iter()
        .map(|row| &*row.text)
        .collect();
    found.sort();
    assert_eq!(
        found,
        [
            "(counter:high :alert/count 100)",
            "(counter:mid :alert/count 10)"
        ],
        "above 1, and at most 100"
    );

    Ok(())
}
