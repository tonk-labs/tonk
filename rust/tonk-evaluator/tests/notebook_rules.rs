//! How the notebook library's rules are planned.
//!
//! Adding, moving or removing one block used to cost time in proportion
//! to the square of the notebook: over a second at 512 blocks. Two rule
//! shapes caused it, and each test here pins one away.
//!
//! - Every structural commit derived the position of every placed block,
//!   and checked each against `block/stray-entry` (does the block hold
//!   another entry that sorts first?). That check read the notebook's
//!   whole sequence per block. It must read only the block's own entries.
//! - The rules deriving an inserted block's position recursed through
//!   `block/position`, the relation every placed block is in, and dialog
//!   evaluates a recursive relation whole. The recursion must run through
//!   the inserted blocks alone.
//!
//! These pin plans rather than counts. Dialog 0.5 exposes no count of the
//! rows a scan passes over, and the search-tree node reads a test can
//! count grow linearly either way: a notebook's entries sit in a few
//! leaves that every scan reads whole, so a rescan costs no extra node.
#![cfg(not(target_arch = "wasm32"))]
// The test commits with the one-step publish: the branch is its own, with
// no other writer, so a lost race cannot happen.
#![allow(deprecated)]

use dialog_capability::Subject;
use dialog_effects::storage::Location;
use dialog_peer::helpers::{open_peer, test_storage, unique_name};
use dialog_query::{DeductiveRule, Environment, Plan, The};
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

/// The notebook library's deductive rules, as dialog has them: analyzed
/// against a branch that holds core, which the library reads.
async fn notebook_rules() -> Vec<DeductiveRule> {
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
    analysis.analysis.deductive_rule_installs()
}

/// Whether `rule` concludes the notebook block attribute `name`.
fn concludes(rule: &DeductiveRule, name: &str) -> bool {
    rule.conclusion()
        .with()
        .iter()
        .any(|(_, field)| is_block_attribute(field.the(), name))
}

fn is_block_attribute(the: &The, name: &str) -> bool {
    the.domain() == "xyz.tonk.notebook.block" && the.name() == Some(name)
}

/// The stray-entry check reads the notebook sequence only through the
/// block, however it is called: no step of its plan scans a notebook's
/// entries with the notebook bound and the entry key free.
#[tokio::test(flavor = "current_thread")]
async fn the_stray_entry_check_reads_only_the_blocks_own_entries() {
    let rules = notebook_rules().await;
    let stray: Vec<_> = rules
        .iter()
        .filter(|rule| concludes(rule, "stray-at"))
        .collect();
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

/// A placed block's position does not wait on an insert's recursion.
///
/// Dialog evaluates a recursive relation whole: every rule in its
/// strongly connected component, from scratch. When the rules deriving an
/// inserted block's position concluded `block/position` too, the
/// component held every placed block of every notebook, and placing one
/// block re-derived them all. So no rule concluding `block/position`
/// reads a position, and the recursion runs through
/// `block/inserted-position` alone.
#[tokio::test(flavor = "current_thread")]
async fn placed_positions_stay_out_of_the_insert_recursion() {
    let rules = notebook_rules().await;
    let reads_position = |rule: &DeductiveRule| {
        rule.plan(&Environment::new())
            .steps
            .iter()
            .filter_map(|step| match step {
                Plan::Concept(_, query) => Some(query),
                _ => None,
            })
            .flat_map(|query| query.predicate.with().iter())
            .any(|(_, field)| {
                is_block_attribute(field.the(), "at")
                    || is_block_attribute(field.the(), "inserted-at")
            })
    };
    let placed: Vec<_> = rules.iter().filter(|rule| concludes(rule, "at")).collect();
    assert!(!placed.is_empty(), "rules conclude `block/position`");
    for rule in placed {
        assert!(
            !reads_position(rule),
            "a rule concluding `block/position` reads a position: {:?}",
            rule.conclusion()
        );
    }
    let inserted = rules
        .iter()
        .filter(|rule| concludes(rule, "inserted-at"))
        .count();
    assert_eq!(
        inserted, 6,
        "two tail rules and four chain rules derive an inserted block's position"
    );
}
