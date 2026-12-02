//! How the notebook library's rules are planned.
//!
//! A structural notebook commit re-derives the position of every block,
//! and each block's position is checked against `block/stray-entry`: does
//! the block hold another entry that sorts first? That check runs once
//! per block, so what it reads per call is what a commit pays per block.
//!
//! Reading the whole notebook sequence per block made add, move and
//! remove quadratic in the notebook (over a second at 512 blocks). Dialog
//! 0.5 exposes no count of the rows a scan passes over, and the
//! search-tree node reads it does let a test count stay linear here,
//! because a notebook's entries sit in a few leaves that every scan reads
//! whole. So this pins the cause instead: the plan dialog makes for the
//! check must not scan a notebook's sequence with the notebook bound and
//! the entry key free. That scan is every entry of the notebook; read
//! with the block bound instead, it is the block's own entries.
#![cfg(not(target_arch = "wasm32"))]
// The test commits with the one-step publish: the branch is its own, with
// no other writer, so a lost race cannot happen.
#![allow(deprecated)]

use dialog_capability::Subject;
use dialog_effects::storage::Location;
use dialog_peer::helpers::{open_peer, test_storage, unique_name};
use dialog_query::{Environment, Plan, The};
use dialog_repository::RepositoryExt as _;
use tonk_evaluator::evaluate::{SyntaxAnalyzeExt as _, SyntaxEvaluateExt as _};
use tonk_notation::{Syntax, expand, parse_at};

const CORE_LIBRARY: &str = include_str!("../../tonk-core/assets/library/core.yaml");
const NOTEBOOK_LIBRARY: &str = include_str!("../../tonk-core/assets/library/notebook.yaml");

async fn library(file: &str, text: &str) -> Syntax {
    let parsed = parse_at(tonk_library::location(file), text);
    assert!(
        parsed.diagnostics.is_empty(),
        "{file}: {:?}",
        parsed.diagnostics
    );
    let mut syntax = parsed.syntax.expect("syntax");
    let unexpanded = expand(&mut syntax, &tonk_library::Bundled).await;
    assert!(unexpanded.is_empty(), "{file} includes: {unexpanded:?}");
    syntax
}

/// The stray-entry check reads the notebook sequence only through the
/// block, however it is called: no step of its plan scans a notebook's
/// entries with the notebook bound and the entry key free.
#[tokio::test(flavor = "current_thread")]
async fn the_stray_entry_check_reads_only_the_blocks_own_entries() {
    let peer = open_peer(
        test_storage().await,
        Location::profile(unique_name("rules")),
    )
    .await
    .expect("the peer opens");
    let env = peer
        .session(b"rules")
        .space(peer.state())
        .allow(Subject::any())
        .await
        .expect("the session opens");
    let repo = peer
        .space(unique_name("repo"))
        .open()
        .perform(&env)
        .await
        .expect("the repository opens");
    let branch = repo
        .branch("main")
        .open()
        .perform(&env)
        .await
        .expect("the branch opens");
    // The notebook library reads core's concepts (`element`, `view`, ...).
    library("core.yaml", CORE_LIBRARY)
        .await
        .evaluate(branch.transaction())
        .perform(&env)
        .await
        .unwrap_or_else(|error| panic!("evaluate core.yaml: {error}"))
        .commit()
        .publish()
        .perform(&env)
        .await
        .unwrap_or_else(|error| panic!("commit core.yaml: {error}"));

    let analysis = library("notebook.yaml", NOTEBOOK_LIBRARY)
        .await
        .analyze(&branch)
        .perform(&env)
        .await
        .unwrap_or_else(|error| panic!("analyze notebook.yaml: {error}"));
    let rules = analysis.analysis.deductive_rule_installs();
    let concludes_stray = |rule: &&dialog_query::DeductiveRule| {
        rule.conclusion().with().iter().any(|(_, field)| {
            field.the().domain() == "xyz.tonk.notebook.block"
                && field.the().name() == Some("stray-at")
        })
    };
    let stray: Vec<_> = rules.iter().filter(concludes_stray).collect();
    assert_eq!(stray.len(), 1, "one rule concludes `block/stray-entry`");

    // Dialog evaluates a deductive concept's body once per binding of
    // `this` (`dialog_query::recall`), so the position rule's `unless`
    // reaches the check with the block bound and nothing else. A query
    // can also ask with the key bound, or with nothing bound.
    let mut failures = vec![];
    for bound in [&["this"][..], &["this", "at"], &[]] {
        let mut scope = Environment::new();
        for name in bound {
            scope.add(*name);
        }
        let plan = stray[0].plan(&scope);
        let mut sequence_reads = 0;
        for step in &plan.steps {
            let Plan::Concept(header, query) = step else {
                continue;
            };
            let sequence = query.predicate.with().iter().find_map(|(name, field)| {
                (matches!(field.the(), The::Collection { .. })
                    && field.the().domain() == "xyz.tonk.notebook")
                    .then_some(name)
            });
            let Some(field) = sequence else {
                continue;
            };
            sequence_reads += 1;
            let is_bound = |operand: &str| {
                query
                    .terms
                    .get(operand)
                    .is_some_and(|term| term.is_bound(&header.env))
            };
            if is_bound("this") && !is_bound(&The::key_operand(field)) {
                failures.push(format!(
                    "called with {bound:?} bound, a step scans a notebook's whole sequence \
                     (bound when it runs: {:?}); the plan: {:#?}",
                    header.env,
                    plan.steps
                        .iter()
                        .map(|step| (step.header().env.clone(), step.as_premise()))
                        .collect::<Vec<_>>()
                ));
            }
        }
        assert_eq!(
            sequence_reads, 2,
            "the check reads two entries of the sequence"
        );
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
