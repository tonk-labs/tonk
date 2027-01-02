//! A whole space brought to 0.6, in Dialog's one migration of it.

use std::collections::{BTreeMap, BTreeSet};
use std::iter;

use dialog_corpus::history::Version;
use dialog_corpus::{Cardinality, Entity, Fact, Instruction, Relation, Statement, Update, Value};
use dialog_notation::live::Reader;
use dialog_notation::{
    Analyzer, ApplyError, Checked, Declaration, Did, DocumentReport, FormReport, check, stage,
};
use dialog_repository::{
    Branch, CommitError, MigrateEnv, Migrated, Migration, Repository, StoredRule, SyncEnv,
    SyncError, Transaction, TransactionBatch, Upstream,
};
use futures_util::future::{try_join, try_join3, try_join5};
use sha2_0_10::{Digest as _, Sha256};

use crate::asked;
use crate::names::{HOME, drawing, hashed, is_rule};
use crate::route;
use crate::seed::{self, is_document};
use crate::store::{
    ReadError, deduces, defines, defining, deriving, facts, library_paths, library_runs,
    names_the_one, naming, opens, renamed, space, stated, states, valued,
};
use crate::text::{self, Latest, Place, aged, latest, place};
use crate::{
    Attribute, Cell, Converted, Kept, Note, Origin, Outcome, Space, cell, convert, declared, moved,
};

/// The path of a route of 0.5.
const ROUTE_PATH: &str = "xyz.tonk.route/path";

/// What the migration says of what it met, on the entity it met: see [`Mark`].
pub(crate) const DOMAIN: &str = "xyz.tonk.migration";

/// What says that a run has gone over the branch, on [`Ran`].
const RAN: &str = "ran";

/// Why a space is not migrated. Nothing of it was written.
#[derive(Debug, thiserror::Error)]
pub enum MigrationError {
    /// The new library does not check: a fault of the application's.
    #[error("the library is refused: {0}")]
    Library(String),
    /// The space's definitions were not read.
    #[error("the space's definitions were not read: {0}")]
    Read(ReadError),
    /// What a text is checked against was not read.
    #[error(transparent)]
    Check(#[from] dialog_notation::Error),
    /// A text was not staged, for a reason that is not the text's.
    #[error(transparent)]
    Stage(ApplyError),
    /// Dialog did not migrate or commit.
    #[error(transparent)]
    Commit(#[from] CommitError),
    /// Dialog did not push what it migrated ([`migrate_and_push`]).
    #[error(transparent)]
    Sync(#[from] SyncError),
}

/// What became of one thing a person's space held.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// What it was.
    pub of: Origin,
    /// Converted, with what its text does not carry over, or why it is kept
    /// as it was.
    pub became: Result<Vec<Note>, Kept>,
}

/// What a migration did.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Each definition of a person's own, in the order they were converted.
    pub entries: Vec<Entry>,
    /// What Dialog did with the rules, and the head it published.
    pub migrated: Migrated,
}

/// A document of the application's own library.
#[derive(Clone, Copy, Debug)]
pub struct Library<'a> {
    /// Where it is from, `/library/core.clj`: what [`Install::record`] is told
    /// it by.
    pub source: &'a str,
    /// Its text.
    pub text: &'a str,
}

/// What a migration puts in the place of the application's library of 0.5.
#[derive(Clone, Copy)]
pub struct Install<'a> {
    /// The documents of the new one, in the order to apply them. Each is a
    /// commit of its own, so that the application can take one back at its
    /// next upgrade and nothing of the person's with it.
    ///
    /// No rule runs in a migration's commits. A command that a document sends,
    /// one that writes a default where there is none, say, does nothing here:
    /// send it in a commit after the migration.
    pub libraries: &'a [Library<'a>],
    /// What the installs of 0.5 asserted. It is withdrawn before the first of
    /// `libraries`: a commit records only what it changes, and a fact that
    /// both libraries state would be missing from the new one's. What defines
    /// a thing stays, as a later run reads it to convert what comes late.
    /// Leave out what an install wrote by a command and the new library does
    /// not state: nothing here writes it again.
    ///
    /// It also tells what of the old library's data a person made their own.
    /// Where a value stands that is none of these, or one of these is gone,
    /// that stays so, whatever `libraries` state. The documents that a library
    /// brings as examples ([`is_document`]) are not taken back, and only what
    /// nobody changed in one is said in the new library's words: another
    /// device may have changed it and not synced yet, and that stands.
    pub withdraw: &'a [Fact],
    /// What to write of an install, by its [`Library::source`] and the version
    /// of its commit. It is written in the last commit, beside what is a
    /// person's.
    pub record: &'a (dyn Fn(&str, &Version) -> Vec<Instruction> + Sync),
}

/// What a space is to the release that opens it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// It holds nothing to convert.
    Current,
    /// A space of 0.6 that holds definitions of 0.5: an import or another
    /// device brought them. Convert them with [`migrate`]. The space works
    /// without: open it whatever comes of that.
    Late,
    /// A space of 0.6 whose head is stored as 0.5 stored one: another device
    /// brought it. Dialog takes no commit on it before [`migrate`], and there
    /// is nothing to ask a person.
    Relaid,
    /// A space that 0.5 made and nothing has converted.
    Earlier,
}

/// The branch that says of which release a space is.
const MAIN: &str = "main";

/// Whether 0.5 wrote `branch` and nothing has converted it. It asks nothing of
/// a server where the head is stored as 0.6 stores one.
///
/// How a head is stored does not tell by itself, for another device may have
/// brought a space of 0.6 back in the layout of 0.5. This device knows a branch
/// that it has seen as one of 0.6. Of another, what the branch holds tells: the
/// mark of a run, or a concept or a rule as only 0.6 stores one.
///
/// That there is nothing of 0.5 to convert does not tell: an account of 0.5 is
/// a `main` as well and has no library, and to move it shuts out every device
/// that still runs 0.5. So a branch that nothing speaks for is one of 0.5, and
/// its person is asked.
pub async fn is_earlier<E: MigrateEnv + Reader>(
    branch: &Branch,
    env: &E,
) -> Result<bool, MigrationError> {
    let earlier = branch.needs_migration(env).await?;
    Ok(earlier && !says_so(branch, env).await.map_err(MigrationError::Read)?)
}

/// Whether the space that `branch` is of is one that 0.5 made and nobody has
/// converted, so that a person has to be asked. A branch beside `main`, such as
/// `meta`, may hold nothing that says so, and where `main` is converted nobody
/// is asked again, unless the branch follows another space than `main` does.
///
/// Whoever writes what says so into a space of 0.5 has it converted without a
/// person asked, and in full: they could convert it themselves.
pub async fn is_unconverted<E: MigrateEnv + Reader>(
    branch: &Branch,
    env: &E,
) -> Result<bool, MigrationError> {
    if !is_earlier(branch, env).await? {
        return Ok(false);
    }
    let main = main_says_so(branch, env).await;
    Ok(!main.map_err(MigrationError::Read)?)
}

/// Whether one of two says so, asked together.
async fn either(
    one: impl Future<Output = Result<bool, ReadError>>,
    other: impl Future<Output = Result<bool, ReadError>>,
) -> Result<bool, ReadError> {
    let (one, other) = try_join(one, other).await?;
    Ok(one || other)
}

/// Whether `main` says it for the branch beside it. It does not for one that
/// follows a space of its own: beside the `main` of a profile stands the
/// branch of each further account, and another's conversion is none of theirs.
async fn main_says_so<E: MigrateEnv + Reader>(branch: &Branch, env: &E) -> Result<bool, ReadError> {
    if branch.name() == MAIN {
        return Ok(false);
    }
    let main = Repository::from(branch.of().clone()).branch(MAIN).open();
    let main = main.perform(env).await?;
    let own = follows(branch);
    if own.is_some() && own != follows(&main) {
        return Ok(false);
    }
    says_so(&main, env).await
}

/// The space elsewhere that `branch` is synced with, as that of an account is.
/// `None` where it is synced with none.
pub fn follows(branch: &Branch) -> Option<String> {
    branch
        .upstreams()
        .iter()
        .find_map(|upstream| match upstream {
            Upstream::Local { .. } => None,
            Upstream::Remote { remote, .. } => Some(remote.did().to_string()),
            // Which it is of is not known, so it is the same as no other.
            Upstream::Unreachable { target, .. } => Some(target.to_string()),
        })
}

async fn says_so<E: MigrateEnv + Reader>(branch: &Branch, env: &E) -> Result<bool, ReadError> {
    if asked::known(branch, env).await? {
        return Ok(true);
    }
    let (marks, states, deduces) = try_join3(
        facts(branch, DOMAIN, env),
        states(branch, env),
        deduces(branch, env),
    )
    .await?;
    Ok(has_run(&marks) || states || deduces)
}

/// What the space at `branch` is. Ask it whenever the branch is opened and
/// after a pull or an import.
///
/// It is how the head is stored that tells, and not what lies in the space:
/// anyone who writes to a space of 0.6 can bring a definition of 0.5 to it.
///
/// The first time on a device it reads every definition the space holds. That
/// there was nothing to convert is kept on the device, and from then on only
/// what has come since is looked at.
///
/// The cells of a notebook alone make no space [`Late`](Standing::Late): one
/// that somebody is typing looks like one of 0.5. A run converts them. What a
/// run wrote over a text that a person changed elsewhere does.
pub async fn standing<E: MigrateEnv + Reader>(
    branch: &Branch,
    env: &E,
) -> Result<Standing, MigrationError> {
    let read = MigrationError::Read;
    let earlier = branch.needs_migration(env).await?;
    let head = branch.revision();
    if !earlier
        && let Some(head) = &head
        // What cannot be compared is read.
        && Box::pin(asked::still(branch, head, env)).await.unwrap_or(false)
    {
        return Ok(Standing::Current);
    }
    if earlier {
        return Ok(match says_so(branch, env).await.map_err(read)? {
            true => Standing::Relaid,
            false => Standing::Earlier,
        });
    }
    // Together: none waits for what another finds, and a device that holds
    // little of the space fetches it.
    let marks = facts(branch, DOMAIN, env);
    let (ours, marks, runs, defines, held) = Box::pin(try_join5(
        // What stands beside a `main` of 0.6 as one of 0.6 is.
        either(says_so(branch, env), main_says_so(branch, env)),
        marks,
        library_runs(branch, env),
        defines(branch, env),
        space(branch, env),
    ))
    .await
    .map_err(read)?;
    if runs {
        return Ok(Standing::Late);
    }
    let marks: BTreeSet<Mark> = marks.into_iter().filter_map(Mark::read).collect();
    // What a person wrote is not read, where a value of a run's is.
    let theirs = latest(branch, Mark::aged(&marks), iter::empty(), env);
    let theirs = Box::pin(theirs).await.map_err(read)?;
    if theirs.values().any(|theirs| theirs.hidden) {
        return Ok(Standing::Late);
    }
    let mut named = BTreeSet::new();
    if defines {
        let outcomes = convert(&held);
        let names = moved(&held);
        let mut all = outcomes.iter();
        if !all.all(|outcome| {
            matches!(outcome.of, Origin::Cell(_))
                || routed(&held, &outcome.of)
                || settled(outcome, &names, &marks) && outdated(outcome, &names, &marks).is_empty()
        }) {
            return Ok(Standing::Late);
        }
        let naming = Box::pin(naming(branch, &held, &theirs, env))
            .await
            .map_err(read)?;
        let kept = outcomes
            .iter()
            .filter(|outcome| outcome.result.is_err() || before(&outcome.of, &marks).is_none());
        let kept = addressed(kept.map(|outcome| &outcome.of));
        if naming
            .iter()
            .any(|(was, now)| was != now && names_one(was, &kept).is_none())
        {
            return Ok(Standing::Late);
        }
        // What names one that is kept says what it did.
        named = crate::moved(&held).into_keys().collect();
        named.retain(|address| {
            let address = address.parse::<Entity>();
            address.is_ok_and(|address| !kept.contains_key(&address))
        });
    }
    let gone = Box::pin(gone(branch, &held, &marks, env));
    let gone = gone.await.map_err(read)?;
    if !gone.is_empty() {
        return Ok(Standing::Late);
    }
    // Another writer may have moved the branch meanwhile.
    if let Some(head) = head
        && branch.revision().is_some_and(|now| now.tree == head.tree)
    {
        asked::keep(branch, &head, named, ours, env).await;
    }
    Ok(Standing::Current)
}

/// Whether [`migrate`] has anything to do on `branch`.
pub async fn needed<E: MigrateEnv + Reader>(
    branch: &Branch,
    env: &E,
) -> Result<bool, MigrationError> {
    Ok(standing(branch, env).await? != Standing::Current)
}

/// The concepts and commands of `origins` by their address.
fn addressed<'a>(origins: impl Iterator<Item = &'a Origin>) -> BTreeMap<Entity, Origin> {
    origins
        .filter_map(|origin| match origin {
            Origin::Concept(of) | Origin::Command(of) => Some((of.parse().ok()?, origin.clone())),
            _ => None,
        })
        .collect()
}

/// What of `kept`, by its address, `fact` names: as its value, or by being
/// said of it.
fn names_one<'a>(fact: &Fact, kept: &'a BTreeMap<Entity, Origin>) -> Option<&'a Origin> {
    let value = match &fact.is {
        Value::Entity(is) => kept.get(is),
        _ => None,
    };
    value.or_else(|| kept.get(&fact.of).filter(|_| hashed(fact.of.as_str())))
}

/// Whether a branch that declares the concepts `held` has `libraries`, or those
/// of another version: most of what they declare is there. `None` where they
/// declare nothing to know them by.
fn has_library(libraries: &[Library<'_>], held: &BTreeSet<String>) -> Option<bool> {
    let texts = libraries.iter().map(|library| library.text);
    let declares = texts.flat_map(|text| text.split("(concept :").skip(1));
    let names = declares.filter_map(|rest| rest.split([' ', '\n', ')']).next());
    let names: BTreeSet<String> = names.map(|name| format!("{name}:")).collect();
    (!names.is_empty()).then(|| names.intersection(held).count() * 2 >= names.len())
}

/// Whether the facts of [`DOMAIN`] say that a run has gone over the branch.
fn has_run(marks: &[Fact]) -> bool {
    marks.iter().any(|fact| fact.the == relation(DOMAIN, RAN))
}

/// Whether an earlier run has said what became of `outcome`.
fn settled(outcome: &Outcome, names: &BTreeMap<String, String>, marks: &BTreeSet<Mark>) -> bool {
    match &outcome.result {
        // What a run made of it stands.
        _ if before(&outcome.of, marks).is_some() && !renames(outcome, names, marks) => true,
        Ok(_) => {
            // The check refused its text then, which is not asked again.
            let refused = Kept::Refused {
                said: String::new(),
            };
            let refused = Mark::kept(&outcome.of, &refused);
            refused.is_none_or(|refused| {
                marks.iter().any(|mark| {
                    (mark.of == refused.of && mark.says == Says::Kept)
                        && mark.said.starts_with(&refused.said)
                })
            })
        }
        Err(kept) => Mark::kept(&outcome.of, kept).is_none_or(|mark| marks.contains(&mark)),
    }
}

/// Which path of a page it is.
fn opened(page: &Entity, path: &Value) -> String {
    let mut sum = Sha256::new();
    sum.update(page.to_string());
    sum.update(path.to_bytes());
    sum.finalize()[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The marks of what else than `outcome` the thing it is of became, by the run
/// of a device that had not seen what a person changed on another: a concept is
/// called otherwise once a changed one has its name.
/// Of one that was converted once there is none, whatever it is called by now.
///
/// The text of a concept or a command says more than what a person changed, so
/// there it is the name, of `names`, that tells.
fn outdated<'a>(
    outcome: &Outcome,
    names: &BTreeMap<String, String>,
    marks: &'a BTreeSet<Mark>,
) -> Vec<&'a Mark> {
    let Ok(converted) = &outcome.result else {
        return Vec::new();
    };
    let Some(now) = Mark::converted(&outcome.of, &converted.text) else {
        return Vec::new();
    };
    if !marks.contains(&now) {
        return Vec::new();
    }
    match &outcome.of {
        Origin::View(..) | Origin::Route(_) => {}
        Origin::Concept(address) | Origin::Command(address) => {
            let name = names.get(address).map(|name| name.trim_start_matches(':'));
            let mut others = marks.iter();
            let renamed = others.any(|mark| {
                mark.of == now.of && mark.says == Says::Became && Some(mark.said.as_str()) != name
            });
            if name.is_none() || !renamed {
                return Vec::new();
            }
        }
        _ => return Vec::new(),
    }
    let others = marks.iter().filter(|mark| {
        (&mark.of, mark.says, mark.part()) == (&now.of, now.says, now.part())
            && mark.said != now.said
    });
    others.collect()
}

/// The marks of what a run made of a route, a view's drawing or a concept that
/// was removed since: on 0.5, by a person whose device had not sent it. A run
/// takes away none of these, as it does a rule.
///
/// Of a route it is one that still opens its page, by what `branch` holds,
/// which is read only where there may be any, and whose path of 0.5 is gone. Its
/// path alone tells: a move withdraws where tonk's own leads and leaves the path
/// that a person gave it, and of any other it says anew where it leads. What
/// tonk's own library had is its own to say, a route at one of its paths too,
/// and a person's change of one of its drawings stays: nothing would draw there
/// until the next library.
async fn gone<E: Reader>(
    branch: &Branch,
    held: &Space,
    marks: &BTreeSet<Mark>,
    env: &E,
) -> Result<BTreeSet<Mark>, ReadError> {
    let changed = |of: &Mark| {
        let mut changed = marks.iter().filter(|mark| mark.says == Says::Changed);
        changed.any(|mark| mark.of == of.of)
    };
    let named = marks.iter().filter(|mark| mark.says == Says::Became);
    let named: BTreeSet<&Entity> = named.map(|mark| &mark.of).collect();
    let converted = marks.iter().filter(|mark| mark.says == Says::Converted);
    let (mut gone, mut routes) = (BTreeSet::new(), Vec::new());
    for mark in converted {
        let of = mark.of.as_str();
        if held.unreadable.contains_key(of) {
            continue;
        }
        match mark.part() {
            Some(facet) => {
                let view = held.views.get(of);
                if !view.is_some_and(|view| view.facets.contains_key(facet)) && !changed(mark) {
                    gone.insert(mark.clone());
                }
            }
            // One at an address that a person chose is known by its name.
            None if of.starts_with("concept:") || named.contains(&mark.of) => {
                if !held.concepts.contains_key(of) && !held.library.contains(of) {
                    gone.insert(mark.clone());
                }
            }
            None if is_rule(of) || held.concepts.contains_key(of) => {}
            None if held.rules.contains_key(of) || held.attributes.contains_key(of) => {}
            None if held.routes.contains_key(of) => {}
            None => routes.push(mark),
        }
    }
    if !routes.is_empty() {
        let library = library_paths();
        let paths = facts(branch, route::DOMAIN, env).await?.into_iter();
        let paths = paths.filter(|fact| {
            fact.the == relation(route::DOMAIN, route::PATH) && !library.contains(&fact.is)
        });
        let opens: BTreeSet<String> = paths.map(|fact| opened(&fact.of, &fact.is)).collect();
        routes.retain(|mark| opens.contains(&mark.said));
    }
    if !routes.is_empty() {
        let paths = valued(branch, ROUTE_PATH, env).await?.into_iter();
        let paths: BTreeSet<Entity> = paths.map(|fact| fact.of).collect();
        let routes = routes.into_iter();
        gone.extend(routes.filter(|mark| !paths.contains(&mark.of)).cloned());
    }
    Ok(gone)
}

/// What of the things in `gone`, and of those that were called otherwise, by
/// `renamed`, a rule still needs that stays: one that
/// somebody wrote on 0.6, say, on a device that did not know of the removal
/// (`known` are all marks, and the rules in `leaving` go).
///
/// What draws in a view, or concludes a concept, goes on doing so under its
/// declaration. A concept that such a rule reads stays as it is. One that
/// is called otherwise now stays without its declaration, so that a new read of
/// the name is refused: it would give the rows of the other one that had it too.
/// Which of the two such a rule was written for is not told, so it reads both. A
/// drawing by the name before is drawn no more. The report says of each concept
/// and command that stays which rules keep it, and of all that is called
/// otherwise which were written with the name before.
async fn needed_still<E: Reader>(
    branch: &Branch,
    gone: &BTreeSet<Mark>,
    renamed: &BTreeMap<&Mark, String>,
    known: &BTreeSet<Mark>,
    leaving: &BTreeSet<String>,
    env: &E,
) -> Result<(BTreeSet<String>, Vec<Entry>), ReadError> {
    let (mut needed, mut told) = (BTreeSet::new(), Vec::new());
    let runs = |mark: &&Mark| mark.says == Says::Runs;
    let all = gone.iter().chain(renamed.keys().copied());
    if !all
        .clone()
        .any(|mark| known.iter().filter(runs).any(|run| run.of == mark.of))
    {
        return Ok((needed, told));
    }
    let [derives, on, reads] = ["derives", "on", "reads"].map(|name| {
        let the = format!("dialog.rule/{name}");
        async move { valued(branch, &the, env).await }
    });
    let (derives, on, reads) = try_join3(derives, on, reads).await?;
    let pairs = |facts: Vec<Fact>| -> Vec<(String, String)> {
        let pairs = facts.into_iter().filter_map(|fact| match fact.is {
            Value::Entity(relation) => Some((fact.of.to_string(), relation.to_string())),
            _ => None,
        });
        pairs.collect()
    };
    let derives = pairs(derives);
    let reads = [pairs(on), pairs(reads)].concat();
    for mark in all {
        let now = renamed.get(mark).map(String::as_str);
        let of = || known.iter().filter(runs).filter(|run| run.of == mark.of);
        let made = of().filter(|run| run.is_of(mark)).filter_map(Mark::this);
        let made: BTreeSet<String> = made.collect();
        // The views of a concept that is gone do not hold it.
        let own: BTreeSet<String> = match mark.part() {
            Some(_) => made.clone(),
            None => of().filter_map(Mark::this).collect(),
        };
        let names = known.iter().filter(|name| {
            (mark.part().is_none() && name.of == mark.of && name.says == Says::Became)
                && Some(name.said.as_str()) != now
        });
        let names: Vec<&str> = names.map(|name| name.said.as_str()).collect();
        let mut relations: BTreeSet<String> =
            names.iter().map(|name| format!("on:{name}")).collect();
        let concluded = derives.iter().filter(|(rule, _)| made.contains(rule));
        relations.extend(concluded.map(|(_, relation)| relation.clone()));
        relations.retain(|relation| relation.strip_prefix("on:") != now || now.is_none());
        let held = |by: &[(String, String)]| -> BTreeSet<String> {
            let by = by.iter().filter(|(rule, relation)| {
                relations.contains(relation) && !own.contains(rule) && !leaving.contains(rule)
            });
            by.map(|(rule, _)| rule.clone()).collect()
        };
        let (read, concluded) = (held(&reads), held(&derives));
        if !read.is_empty() || !concluded.is_empty() {
            let whole = !read.is_empty() && mark.part().is_none();
            if mark.part().is_none() || now.is_some() {
                let address = mark.of.to_string();
                // A command is declared, and no rule concludes it.
                let ruled = made.iter().any(|this| is_rule(this));
                let of = match (mark.part(), ruled) {
                    (Some(facet), _) => Origin::View(address, facet.to_string()),
                    (None, true) => Origin::Concept(address),
                    (None, false) => Origin::Command(address),
                };
                let concludes = |rule: &String| {
                    let of = derives.iter().filter(|(by, _)| by == rule);
                    let of = of.map(|(_, relation)| relation.replacen("on:", ":", 1));
                    of.collect()
                };
                let by = read.union(&concluded);
                let by = by.map(|rule| (rule.clone(), concludes(rule))).collect();
                let drawn = relations.iter().filter(|_| mark.part().is_some());
                let drawn = drawn.filter_map(|on| on.strip_prefix("on:"));
                let drawn = drawn.filter(|name| name.contains(".view/"));
                let called = names.iter().copied().chain(drawn);
                let called = called.map(|name| format!(":{name}"));
                let called = called.collect::<Vec<_>>().join(", ");
                let now = now.map(|now| format!(":{now}"));
                let became = Err(Kept::Needed { called, now, by });
                told.push(Entry { of, became });
            }
            let made = made.into_iter();
            needed.extend(made.filter(|this| match (now, is_rule(this)) {
                // Its rows go on under the name, and the name is refused.
                (Some(_), rule) => rule && whole,
                (None, rule) => whole || !rule,
            }));
        }
    }
    Ok((needed, told))
}

/// The full name that the text of a view's facet declares.
fn declares(text: &str) -> Option<&str> {
    text.split_once(" :the ")?.1.split(' ').next()
}

/// Whether `outcome` has a name now, of `names` for a concept or a command, that
/// no earlier run gave it, though one gave it another: two devices that moved
/// apart gave one name to two definitions.
fn renames(outcome: &Outcome, names: &BTreeMap<String, String>, marks: &BTreeSet<Mark>) -> bool {
    let Ok(converted) = &outcome.result else {
        return false;
    };
    let (says, now) = match &outcome.of {
        Origin::Concept(address) | Origin::Command(address) => {
            let name = names.get(address).map(|name| name.trim_start_matches(':'));
            (Says::Became, name.map(ToString::to_string))
        }
        Origin::View(..) => (Says::Runs, declares(&converted.text).and_then(drawing)),
        _ => return false,
    };
    let (Some(of), Some(now)) = (Mark::on(&outcome.of, says, |part| part.into()), now) else {
        return false;
    };
    let given = marks.iter().filter(|mark| {
        (&mark.of, mark.says, mark.part()) == (&of.of, says, of.part()) && !mark.stays()
    });
    let given = given.filter_map(|mark| match says {
        Says::Runs => mark.this().filter(|this| this.starts_with("concept:")),
        _ => Some(mark.said.clone()),
    });
    let given: BTreeSet<String> = given.collect();
    !given.is_empty() && !given.contains(&now)
}

/// The mark of the text that an earlier run made of `of`.
fn before(of: &Origin, marks: &BTreeSet<Mark>) -> Option<Mark> {
    if matches!(of, Origin::Cell(_)) {
        return None;
    }
    let now = Mark::on(of, Says::Converted, str::to_string)?;
    let mut marks = marks.iter();
    let held =
        marks.find(|mark| (&mark.of, mark.says, mark.part()) == (&now.of, now.says, now.part()));
    held.cloned()
}

/// A view of the library that a space has its own of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    /// Its short name, `member-view/ui`.
    pub name: String,
    /// The relation it is drawn by, `xyz.tonk.member.view/ui`.
    pub relation: String,
    /// The rules that draw the space's own.
    pub rules: BTreeSet<Entity>,
}

/// The views of the library that the space at `branch` has its own of, once
/// it is converted. Ask before a newer library is installed, and take
/// [`beside`] of it away after: two would draw in one place. One that the
/// person has uninstalled since is not among them.
pub async fn changed<E: Reader>(branch: &Branch, env: &E) -> Result<Vec<Changed>, MigrationError> {
    let marks = facts(branch, DOMAIN, env)
        .await
        .map_err(MigrationError::Read)?;
    let marks: BTreeSet<String> = marks
        .into_iter()
        .filter_map(Mark::read)
        .filter(|mark| mark.says == Says::Changed)
        .map(|mark| mark.said)
        .collect();
    let mut changed = Vec::new();
    for said in marks {
        let Some((name, relation)) = said.split_once(' ') else {
            continue;
        };
        let rules = deriving(branch, relation, env).await;
        let rules = rules.map_err(MigrationError::Read)?;
        if !rules.is_empty() {
            changed.push(Changed {
                name: name.into(),
                relation: relation.into(),
                rules: rules.into_iter().collect(),
            });
        }
    }
    Ok(changed)
}

/// Of `library`, all that a library stores, what its own view is where the
/// space has one of `changed`. Install the library whole, as its other views
/// may place that one and are refused without it, and retract these in a
/// commit after it, in the same publish.
pub fn beside<'a>(library: &'a [Fact], changed: &[Changed]) -> Vec<&'a Fact> {
    let the = relation("dialog.rule", "derives");
    let gives_way = |fact: &&Fact| {
        let Value::Entity(on) = &fact.is else {
            return false;
        };
        let on = on.to_string();
        let mut changed = changed.iter();
        fact.the == the
            && changed.any(|view| {
                on.strip_prefix("on:") == Some(&view.relation) && !view.rules.contains(&fact.of)
            })
    };
    let rules: BTreeSet<&Entity> = library
        .iter()
        .filter(gives_way)
        .map(|fact| &fact.of)
        .collect();
    let library = library.iter();
    library.filter(|fact| rules.contains(&fact.of)).collect()
}

/// Bring what 0.5 wrote on `branch` to 0.6, in one move of its head: tonk's
/// earlier library withdrawn and `library` put in its place, a person's
/// concepts, commands, views and cells converted, and their other rules moved
/// by Dialog. `None`, with nothing written, where that has been done, or the
/// branch holds nothing of tonk's 0.5.
///
/// It asks this of itself and not of [`Branch::needs_migration`] alone: a
/// space that Dialog has moved by itself, in a build of tonk without this, is
/// converted as well.
///
/// The old library is withdrawn in one commit, each of the new one's documents
/// is put in in one, and what is a person's is written in one after them, with
/// what records the installs. No one sees one of them without the others: a
/// program that stops in between has written nothing.
///
/// Where a run has gone over the branch before, or 0.6 made it, and this one is
/// over what came since, the library is there. It is read and not put in
/// again, and [`Install::record`] is not asked.
///
/// `analyzer` is one that knows nothing yet but how the application checks:
/// its policies, say.
///
/// What does not convert stays stored as it was, runs nowhere, and is in the
/// [`Report`] with its reason. The branch says the same, as facts of the
/// entity it is stored under: `xyz.tonk.migration/kept`. What is converted
/// but for a style, a font or an attribute says that in the same way, one fact
/// for each: `xyz.tonk.migration/without`.
///
/// Pull before this, as [`Branch::migrate`] says.
pub async fn migrate<E: MigrateEnv + Reader>(
    branch: &Branch,
    install: &Install<'_>,
    analyzer: &Analyzer,
    env: &E,
) -> Result<Option<Report>, MigrationError> {
    let Some((entries, batch)) = Box::pin(chain(branch, install, analyzer, false, env)).await?
    else {
        return Ok(None);
    };
    let migrated = Box::pin(batch.migrate().perform(env)).await?;
    Ok(Some(Report { entries, migrated }))
}

/// [`migrate`] for a branch that has a remote: `branch` goes forward only once
/// the remote took all of it, so no other device holds a move of its own beside
/// this one. Nothing is left to push then.
///
/// Pull before this. Where another device was first the remote refuses it,
/// [`PushError::NonFastForward`] under [`MigrationError::Sync`], and the branch
/// is as it was, as it is after every other error: pull, and call this again.
/// `None` where there is nothing to bring over, and nothing is pushed then.
/// `sending` is called once all of it is converted, before the remote is asked
/// to take it.
///
/// [`PushError::NonFastForward`]: dialog_repository::PushError::NonFastForward
pub async fn migrate_and_push<E: SyncEnv + Reader>(
    branch: &Branch,
    install: &Install<'_>,
    analyzer: &Analyzer,
    sending: &(dyn Fn() + Sync),
    env: &E,
) -> Result<Option<Report>, MigrationError> {
    let Some((entries, batch)) = Box::pin(chain(branch, install, analyzer, true, env)).await?
    else {
        return Ok(None);
    };
    sending();
    let migrated = Box::pin(batch.migrate().push(branch).perform(env)).await?;
    Ok(Some(Report { entries, migrated }))
}

/// All that a run writes, in one chain that has not moved the branch yet, begun
/// to be pushed where `to_push` says so.
async fn chain<E: MigrateEnv + Reader>(
    branch: &Branch,
    install: &Install<'_>,
    analyzer: &Analyzer,
    to_push: bool,
    env: &E,
) -> Result<Option<(Vec<Entry>, TransactionBatch)>, MigrationError> {
    if !needed(branch, env).await? {
        return Ok(None);
    }
    let mut held = Box::pin(space(branch, env))
        .await
        .map_err(MigrationError::Read)?;
    let marks = facts(branch, DOMAIN, env)
        .await
        .map_err(MigrationError::Read)?;
    // Another device may have changed on 0.5 what is converted here. Without
    // one, a text that comes out otherwise than before is what it was called.
    let again = branch.needs_migration(env).await?
        || library_runs(branch, env)
            .await
            .map_err(MigrationError::Read)?;
    // A space that 0.6 made has the new library, or is one that takes none. A
    // mark does not say that it is there, for anyone can write one.
    let ran = !again || {
        let stated = stated(branch, env).await.map_err(MigrationError::Read)?;
        has_library(install.libraries, &stated).unwrap_or_else(|| has_run(&marks))
    };
    let marks: BTreeSet<Mark> = marks.into_iter().filter_map(Mark::read).collect();
    // Where a library states a document anew, what stands there is asked too.
    let documents = install.withdraw.iter().filter(|fact| is_document(fact));
    let documents = documents.filter(|_| !ran).map(place);
    let latest = Box::pin(latest(branch, Mark::aged(&marks), documents, env)).await;
    let latest = latest.map_err(MigrationError::Read)?;
    for ((the, of), theirs) in latest.iter().filter(|(_, theirs)| theirs.hidden) {
        if let Value::String(source) = &theirs.is
            && the == text::SOURCE
        {
            let source = source.clone();
            held.cells.insert(of.to_string(), Cell { source });
        }
        if let Some(route) = held.routes.get_mut(of.as_str())
            && let Value::Entity(page) = &theirs.is
            && the == text::ROUTED
        {
            route.page = page.to_string();
        }
    }
    // What each concept is called, with the relations of its fields.
    let named: Vec<(Mark, BTreeSet<String>)> = held
        .names
        .iter()
        .filter_map(|(name, address)| {
            let fields = held.concepts.get(address)?.fields.values();
            let relations = fields.filter_map(|field| held.attributes.get(field));
            let mark = Mark {
                of: address.parse().ok()?,
                says: Says::Named,
                said: name.clone(),
            };
            Some((mark, relations.map(|field| field.id.clone()).collect()))
        })
        .collect();
    let naming = Box::pin(naming(branch, &held, &latest, env))
        .await
        .map_err(MigrationError::Read)?;
    let mut outcomes = convert(&held);
    loop {
        let begin = match to_push {
            true => branch.migration().to_push(),
            false => branch.migration().alone(),
        };
        let Some(begun) = Box::pin(begin.perform(env)).await? else {
            return Ok(None);
        };
        let attempt = attempt(
            branch, begun, &outcomes, &marks, install, ran, &held, &named, &naming, &latest,
            analyzer, env, again,
        );
        match Box::pin(attempt).await? {
            Attempt::Done(entries, batch) => return Ok(Some((entries, *batch))),
            // The chain went with the text that was refused. What rests on
            // that text is refused by the check, the next time round.
            Attempt::Refused(refused) => {
                for (at, said) in refused {
                    outcomes[at].result = Err(Kept::Refused { said });
                }
            }
        }
    }
}

enum Attempt {
    /// What became of each thing, and the chain with all of it.
    Done(Vec<Entry>, Box<TransactionBatch>),
    /// The outcomes at these places are not written, each with why.
    Refused(Vec<(usize, String)>),
}

#[allow(clippy::too_many_arguments)]
async fn attempt<E: MigrateEnv + Reader>(
    branch: &Branch,
    begun: Migration,
    outcomes: &[Outcome],
    marks: &BTreeSet<Mark>,
    install: &Install<'_>,
    ran: bool,
    held: &Space,
    named: &[(Mark, BTreeSet<String>)],
    naming: &[(Fact, Fact)],
    latest: &BTreeMap<Place, Latest>,
    analyzer: &Analyzer,
    env: &E,
    rewrite: bool,
) -> Result<Attempt, MigrationError> {
    let mut analyzer = analyzer.clone().for_migration();
    let Migration { batch, rules, .. } = begun;
    let old = &held.library;
    let (withdrawn, mut rules): (Vec<StoredRule>, Vec<StoredRule>) = rules
        .into_iter()
        .partition(|rule| old.contains(&rule.entity().to_string()));
    // One that Dialog has moved is a rule of this release, and is uninstalled
    // as any other.
    let mut own: Vec<String> = held.running.intersection(old).cloned().collect();
    let mut running: BTreeSet<&String> = held.running.difference(old).collect();
    // A person's change of one of its views takes that one's place as it is
    // written after it. The library of a run before may have had another text
    // than this one, so what draws there is uninstalled.
    let mut uninstalls = BTreeSet::new();
    let late = outcomes.iter().filter(|_| ran).filter_map(|outcome| {
        let converted = outcome.result.as_ref().ok()?;
        let mark = Mark::changed(&outcome.of, converted)?;
        (!marks.contains(&mark)).then_some(converted.instead_of.as_ref()?)
    });
    for (short, long) in late {
        let drawn = deriving(branch, long, env).await;
        let drawn = drawn.map_err(MigrationError::Read)?;
        own.extend(drawn.iter().map(ToString::to_string));
        uninstalls.insert(short);
    }
    let mut transaction = batch.transaction();
    for rule in withdrawn {
        transaction = transaction.retract(rule);
    }
    let stated = install.withdraw.iter();
    let stated = stated.filter(|fact| !defining(fact) && !is_document(fact));
    let stated: Vec<&Fact> = stated.filter(|_| !ran).collect();
    for fact in &stated {
        transaction = transaction.retract(Naming((*fact).clone()));
    }
    transaction = Box::pin(uninstalled(branch, transaction, &analyzer, own, env)).await?;
    let mut batch = Box::pin(transaction.commit().perform(env)).await?;
    let mut entries = Vec::new();
    let mut said = BTreeSet::new();
    let mut versions = Vec::new();
    // The blocks that a library says in new words.
    let mut reworded = BTreeSet::new();
    for library in install.libraries {
        let mut checked = Box::pin(check(&analyzer, branch, library.text, env)).await?;
        if let Some(said) = refusal(&checked) {
            // One that is there already stays, whatever has come beside it.
            // What rests on it is refused in its turn.
            if ran {
                continue;
            }
            return Err(MigrationError::Library(said));
        }
        if !ran {
            // A document is written fact by fact, only what is not there.
            let asked = stage(branch.transaction(), &analyzer, &checked, env);
            let parted = match Box::pin(asked).await {
                Ok((_, did)) => seed::parted(library.text, &did),
                Err(error) => return Err(MigrationError::Library(error.to_string())),
            };
            let mut documents = Vec::new();
            if let Some((text, said)) = parted {
                checked = Box::pin(check(&analyzer, branch, &text, env)).await?;
                if let Some(said) = refusal(&checked) {
                    return Err(MigrationError::Library(said));
                }
                documents = said;
            }
            let staged = stage(batch.transaction(), &analyzer, &checked, env);
            let (mut transaction, did) = match Box::pin(staged).await {
                Ok(staged) => staged,
                Err(error) => return Err(MigrationError::Library(error.to_string())),
            };
            let there = documents.clone();
            let there = seed::theirs(branch, there, install.withdraw, old, env);
            let there = Box::pin(there).await.map_err(MigrationError::Read)?;
            let there: Vec<&Fact> = there.iter().map(|there| &there.stated.fact).collect();
            for document in documents {
                if !there.contains(&&document.fact) {
                    transaction = transaction.assert(document);
                    continue;
                }
                // Tonk's own words that nobody changed become its new ones, as
                // old as they were: an edit that is not synced yet is later.
                let fact = &document.fact;
                let was = latest.get(&place(fact)).filter(|was| was.alone);
                if let Some(was) = was.filter(|was| was.is != fact.is)
                    && document.is_one()
                    && install.withdraw.contains(&Fact {
                        is: was.is.clone(),
                        ..fact.clone()
                    })
                {
                    if fact.the.to_string() == text::SOURCE {
                        reworded.insert(fact.of.to_string());
                    }
                    said.insert(Mark::age(fact, was.age));
                    transaction = transaction.assert(document);
                }
            }
            let states = seed::stated(&did);
            let theirs = seed::theirs(branch, states, install.withdraw, old, env);
            for theirs in Box::pin(theirs).await.map_err(MigrationError::Read)? {
                transaction = transaction.assert(theirs);
            }
            // A route of the old library goes with the page it opens.
            let declares = |page: &str| {
                let mut declared = checked.declarations().iter();
                declared.any(|declaration| match declaration {
                    Declaration::Claim(claim) => claim.claim.name == page,
                    _ => false,
                })
            };
            for outcome in outcomes.iter().filter(|outcome| routed(held, &outcome.of)) {
                let Ok(converted) = &outcome.result else {
                    continue;
                };
                if let Some((page, path)) = route::fact(&converted.text)
                    && declares(page.to_string().trim_end_matches(':'))
                {
                    transaction = transaction.assert(PagePath { page, path });
                    said.extend(Mark::converted(&outcome.of, &converted.text));
                    entries.push(Entry {
                        of: outcome.of.clone(),
                        became: Ok(Vec::new()),
                    });
                }
            }
            // One that says nothing new has a version of its own as well.
            batch = Box::pin(transaction.commit().allow_empty().perform(env)).await?;
            versions.push((library.source, batch.version()));
        }
        analyzer.applied(&checked);
    }

    let became = moved(held);
    let mut transaction = batch.transaction();
    for ((the, of), theirs) in latest.iter().filter(|(_, theirs)| theirs.hidden) {
        let the: Relation = the
            .parse()
            .map_err(|error| MigrationError::Read(Box::new(error)))?;
        let (of, is) = (of.clone(), theirs.is.clone());
        let fact = Fact { the, of, is };
        said.insert(Mark::age(&fact, theirs.age));
        transaction = transaction.assert(Settled(fact));
    }
    let mut unwritten = Vec::new();
    for (at, outcome) in outcomes.iter().enumerate() {
        let of = outcome.of.clone();
        if routed(held, &of) {
            continue;
        }
        if matches!(&of, Origin::Cell(cell) if reworded.contains(cell)) {
            continue;
        }
        let (text, converted) = match &outcome.result {
            Ok(converted) => (converted.text.as_str(), converted),
            // What a run made of it stands, and Dialog did not move it since.
            Err(_) if !rewrite && before(&of, marks).is_some() => {
                said.extend(before(&of, marks));
                entries.push(Entry {
                    of,
                    became: Ok(Vec::new()),
                });
                continue;
            }
            Err(kept) => {
                said.extend(Mark::kept(&of, kept));
                entries.push(Entry {
                    of,
                    became: Err(kept.clone()),
                });
                continue;
            }
        };
        if matches!(of, Origin::Route(_)) {
            // The text needs `:page/path`, which the library may not declare.
            let Some((page, path)) = route::fact(text) else {
                let kept = Kept::Refused { said: text.into() };
                said.extend(Mark::kept(&of, &kept));
                entries.push(Entry {
                    of,
                    became: Err(kept),
                });
                continue;
            };
            let mark = Mark::converted(&of, text);
            let held = before(&of, marks).filter(|_| !rewrite);
            let again = held.is_some() || mark.as_ref().is_some_and(|mark| marks.contains(mark));
            let mark = held.or(mark);
            // One converted before may have been taken away since.
            if !again {
                transaction = transaction.assert(PagePath { page, path });
            }
            said.extend(mark);
            entries.push(Entry {
                of,
                became: Ok(converted.notes.clone()),
            });
            continue;
        }
        let forms = match of {
            Origin::Cell(_) => cell::live(text).join("\n"),
            _ => text.to_string(),
        };
        let checked = Box::pin(check(&analyzer, branch, &forms, env)).await?;
        if let Some(refused) = refusal(&checked) {
            // The library's is to be drawn then, and it was uninstalled.
            let instead_of = converted.instead_of.as_ref();
            if instead_of.is_some_and(|(short, _)| uninstalls.contains(short)) {
                unwritten.push((at, refused));
                continue;
            }
            let kept = Kept::Refused { said: refused };
            said.extend(Mark::kept(&of, &kept));
            entries.push(Entry {
                of,
                became: Err(kept),
            });
            continue;
        }
        let mark = Mark::converted(&of, text);
        // One converted before is not written again: it may have been changed
        // or uninstalled since.
        let anew = rewrite || renames(outcome, &became, marks);
        let held = before(&of, marks).filter(|_| !anew);
        let again = held.is_some() || mark.as_ref().is_some_and(|mark| marks.contains(mark));
        let mark = held.or(mark);
        said.extend(mark);
        if let Origin::Concept(address) | Origin::Command(address) = &of
            && let Some(name) = became.get(address)
        {
            let name = name.trim_start_matches(':');
            said.extend(Mark::on(&of, Says::Became, |_| name.to_string()));
        }
        if let Origin::Cell(address) = &of {
            if let Ok(of) = address.parse() {
                let the = text::SOURCE.parse().expect("a relation");
                let is = Value::String(text.to_string());
                let fact = Fact { the, of, is };
                let age = latest.get(&place(&fact)).map_or(0, |latest| latest.age);
                said.insert(Mark::age(&fact, age));
                transaction = transaction.assert(Settled(fact));
            }
        } else {
            // Two commands may have one rule.
            let moved = converted.replaces.iter();
            let moved = moved.filter(|address| running.remove(address));
            let moved = moved.cloned().collect();
            transaction = Box::pin(uninstalled(branch, transaction, &analyzer, moved, env)).await?;
            for address in &converted.replaces {
                let place = |rule: &StoredRule| rule.entity().to_string() == *address;
                if let Some(at) = rules.iter().position(place) {
                    transaction = transaction.retract(rules.remove(at));
                }
            }
            said.extend(Mark::changed(&of, converted));
            if !again {
                transaction = match Box::pin(stage(transaction, &analyzer, &checked, env)).await {
                    Ok((transaction, did)) => {
                        let mark = Mark::converted(&of, text);
                        if let Some(mark) = mark {
                            let alone = alone(&of, &became, &checked);
                            let parts = installed(&did);
                            let parts = parts.map(|(form, this)| match alone(form) {
                                true => mark.runs(this),
                                false => mark.with(this),
                            });
                            said.extend(parts);
                        }
                        said.extend(replaced(converted, &did));
                        transaction
                    }
                    Err(error @ (ApplyError::Evaluation(_) | ApplyError::Commit(_))) => {
                        return Err(MigrationError::Stage(error));
                    }
                    Err(error) => return Ok(Attempt::Refused(vec![(at, error.to_string())])),
                };
            }
            analyzer.applied(&checked);
        }
        let without = converted.notes.iter();
        said.extend(without.filter_map(|note| Mark::without(&of, note)));
        entries.push(Entry {
            of,
            became: Ok(converted.notes.clone()),
        });
    }
    if !unwritten.is_empty() {
        return Ok(Attempt::Refused(unwritten));
    }
    let kept = entries.iter().filter(|entry| entry.became.is_err());
    let kept = addressed(kept.map(|entry| &entry.of));
    // The library says the words of its own commands again, under what they
    // are called now.
    for (was, now) in naming.iter().filter(|(was, _)| !stated.contains(&was)) {
        // What names one that is kept says what it did.
        if let Some(origin) = names_one(was, &kept) {
            let of = Origin::Fact(was.of.to_string(), was.the.to_string());
            let origin = origin.clone();
            let became = Err(Kept::Needs { origin });
            said.extend(Mark::kept(&of, &became.clone().unwrap_err()));
            entries.push(Entry { of, became });
        } else if was != now {
            // A later run finds the name of the home at what it is now.
            if let Value::Entity(page) = &was.is
                && opens(was)
                && !old.contains(page.as_str())
            {
                said.insert(Mark {
                    of: page.clone(),
                    says: Says::Named,
                    said: HOME.into(),
                });
            }
            transaction = transaction.retract(Naming(was.clone()));
            if let Some(latest) = latest.get(&place(was)).filter(|_| names_the_one(was)) {
                said.insert(Mark::age(now, latest.age));
            }
            transaction = transaction.assert(Naming(now.clone()));
        }
    }
    let own = outcomes.iter().filter(|outcome| !routed(held, &outcome.of));
    let own: Vec<&Outcome> = own.collect();
    let said_by = (held, marks, &said);
    let rest = superseded(
        branch,
        transaction,
        &analyzer,
        install.libraries,
        (&own, &became),
        said_by,
        env,
    );
    let (mut transaction, gone, needed) = Box::pin(rest).await?;
    entries.extend(needed);
    said.retain(|mark| !gone.contains(mark));
    // What the space holds values of and nothing declares: a part of tonk's
    // library that came by no install, say, and that no install brings again.
    let texts = install.libraries.iter().map(|library| library.text);
    let own = outcomes.iter().filter_map(|of| of.result.as_ref().ok());
    let declared = declared(texts.chain(own.map(|own| own.text.as_str())));
    let told: BTreeSet<&Origin> = outcomes.iter().map(|outcome| &outcome.of).collect();
    for (address, attribute) in &held.attributes {
        let of = Origin::Attribute(address.clone());
        let relation = attribute.relation();
        if told.contains(&of)
            || workings(relation)
            || declared.contains(relation)
            || !Box::pin(holds(branch, attribute, install.withdraw, env)).await?
        {
            continue;
        }
        let relation = relation.to_string();
        let kept = Kept::Undeclared { relation };
        said.extend(Mark::kept(&of, &kept));
        entries.push(Entry {
            of,
            became: Err(kept),
        });
    }
    // What is left Dialog converts. It names the concept of each after.
    let moved: BTreeSet<String> = rules
        .iter()
        .flat_map(|rule| rule.concludes().iter().map(ToString::to_string))
        .collect();
    let named = named.iter().filter(|(_, held)| !held.is_disjoint(&moved));
    said.extend(named.map(|(mark, _)| mark.clone()));
    for mark in said.difference(marks) {
        transaction = transaction.assert(mark.clone());
    }
    // One that converts now is kept no more, or goes without less.
    for mark in marks
        .difference(&said)
        .filter(|mark| matches!(mark.says, Says::Kept | Says::Without))
    {
        transaction = transaction.retract(mark.clone());
    }
    // Asked once: an attempt that is given up does not come here.
    for (source, version) in &versions {
        for record in (install.record)(source, version) {
            transaction = transaction.assert(Recorded(record));
        }
    }
    transaction = transaction.assert(Ran);
    let mut batch = Box::pin(transaction.commit().perform(env)).await?;
    for (from, to) in carried(held, marks) {
        batch = batch.carries(from, to);
    }
    // What another device made of a rule is there under its new address alone.
    for (rule, by) in marks.union(&said).filter_map(Mark::replaced) {
        batch = batch.replaces(rule, by);
    }
    Ok(Attempt::Done(entries, Box::new(batch)))
}

/// Every name that a run writes anew, here or on another device, with what it
/// becomes: Dialog finds by it what an edit that was not sent has replaced. It
/// is said in every run, for what another device wrote is there under its new
/// name alone.
///
/// Two devices that called a definition otherwise on 0.5 each gave it a name,
/// and each left its own in `marks`.
fn carried(held: &Space, marks: &BTreeSet<Mark>) -> BTreeSet<(Entity, Entity)> {
    let now = moved(held);
    let now = now
        .iter()
        .filter_map(|(address, now)| renamed(address, now));
    let became = marks.iter().filter(|mark| mark.says == Says::Became);
    let became = became.filter_map(|mark| renamed(mark.of.as_str(), &mark.said));
    now.chain(became).collect()
}

/// Whether `of` is a route of the library's own.
fn routed(held: &Space, of: &Origin) -> bool {
    let Origin::Route(address) = of else {
        return false;
    };
    held.routes.get(address).is_some_and(|route| route.library)
}

/// `transaction` without what else `outcomes` became by the run of a device that
/// had not seen what a person changed, and without what it made of what they
/// removed ([`gone`]), and the marks of both, which go with it, and what is to
/// be told of what stays though it was removed ([`needed_still`]).
/// The marks are those on `branch`, which holds `held`, and the ones that this
/// run writes.
///
/// A path leads to the page that was chosen last, and to no other. A view draws
/// as it was changed last, and a concept is declared once.
async fn superseded<E: MigrateEnv + Reader>(
    branch: &Branch,
    mut transaction: Transaction<TransactionBatch>,
    analyzer: &Analyzer,
    libraries: &[Library<'_>],
    (outcomes, names): (&[&Outcome], &BTreeMap<String, String>),
    (held, marks, said): (&Space, &BTreeSet<Mark>, &BTreeSet<Mark>),
    env: &E,
) -> Result<(Transaction<TransactionBatch>, BTreeSet<Mark>, Vec<Entry>), MigrationError> {
    let known: BTreeSet<Mark> = marks.union(said).cloned().collect();
    let outdated = outcomes.iter().flat_map(|of| outdated(of, names, &known));
    let mut outdated: Vec<&Mark> = outdated.collect();
    let gone = Box::pin(gone(branch, held, marks, env)).await;
    let gone = gone.map_err(MigrationError::Read)?;
    // One whose name of 0.5 leads to another now is that one: an edit.
    let led: BTreeSet<&str> = held.names.values().map(String::as_str).collect();
    let drawn = outcomes.iter().filter_map(|outcome| match &outcome.of {
        Origin::View(address, facet) => {
            let name = declares(&outcome.result.as_ref().ok()?.text)?;
            Some(((address.as_str(), facet.as_str()), name))
        }
        _ => None,
    });
    let drawn: BTreeMap<(&str, &str), &str> = drawn.collect();
    let renamed = outdated.iter().filter_map(|mark| {
        let of = mark.of.as_str();
        if let Some(facet) = mark.part() {
            let name = drawn.get(&(of, facet)).filter(|_| led.contains(of))?;
            let now = drawing(name)?;
            let mut declared = known.iter().filter(|run| run.is_of(mark));
            let other = declared.any(|run| {
                let this = run.this();
                this.is_some_and(|this| this.starts_with("concept:") && this != now)
            });
            return other.then(|| (*mark, name.to_string()));
        }
        let name = names.get(of).filter(|_| led.contains(of))?;
        let name = name.trim_start_matches(':');
        let other = |was: &Mark| {
            (&was.of, was.says) == (&mark.of, Says::Became) && was.said.as_str() != name
        };
        known.iter().any(other).then(|| (*mark, name.to_string()))
    });
    let renamed: BTreeMap<&Mark, String> = renamed.collect();
    outdated.extend(&gone);
    // Another route may lead there still.
    let leads = outcomes.iter().filter_map(|of| {
        let converted = of.result.as_ref().ok()?;
        Mark::converted(&of.of, &converted.text).map(|mark| mark.said)
    });
    let leads: BTreeSet<String> = leads.collect();
    if outdated.is_empty() {
        return Ok((transaction, BTreeSet::new(), Vec::new()));
    }
    let paths = facts(branch, route::DOMAIN, env).await;
    for Fact { the, of, is } in paths.map_err(MigrationError::Read)? {
        let path = opened(&of, &is);
        if the == relation(route::DOMAIN, route::PATH)
            && !leads.contains(&path)
            && outdated.iter().any(|mark| mark.said == path)
        {
            let page = of;
            transaction = transaction.retract(PagePath { page, path: is });
        }
    }
    let ran = |mark: &&Mark| outdated.iter().any(|of| mark.is_of(of));
    let runs = known.iter().filter(|mark| mark.says == Says::Runs);
    let (ran, stands): (Vec<&Mark>, Vec<&Mark>) = runs.partition(ran);
    // What something else is made of as well stays, and the library.
    let mut stands: BTreeSet<String> = stands.into_iter().filter_map(Mark::this).collect();
    for library in libraries {
        let checked = Box::pin(check(analyzer, branch, library.text, env)).await?;
        if refusal(&checked).is_none() {
            let staged = stage(branch.transaction(), analyzer, &checked, env);
            let (_, did) = Box::pin(staged).await.map_err(MigrationError::Stage)?;
            stands.extend(installed(&did).map(|(_, this)| this.to_string()));
        }
    }
    let leaving: BTreeSet<String> = ran.iter().filter_map(|mark| mark.this()).collect();
    let leaving: BTreeSet<String> = leaving.difference(&stands).cloned().collect();
    let needed = needed_still(branch, &gone, &renamed, &known, &leaving, env).await;
    let (needed, told) = needed.map_err(MigrationError::Read)?;
    for this in leaving.difference(&needed) {
        // One may have been uninstalled since.
        let text = format!("(uninstall {this})");
        let checked = Box::pin(check(analyzer, branch, &text, env)).await?;
        let asked = stage(branch.transaction(), analyzer, &checked, env);
        if Box::pin(asked).await.is_ok() {
            let this = vec![this.clone()];
            let after = uninstalled(branch, transaction, analyzer, this, env);
            transaction = Box::pin(after).await?;
        }
    }
    // It has the name that it is called by now.
    let named = known.iter().filter(|mark| {
        let now = |now: &Mark| now.says == Says::Became && now.of == mark.of;
        mark.says == Says::Became && !said.contains(*mark) && said.iter().any(now)
    });
    let named: Vec<&Mark> = named.collect();
    let marks = outdated.into_iter().chain(ran).chain(named);
    let marks: BTreeSet<Mark> = marks.cloned().collect();
    for mark in &marks {
        transaction = transaction.retract(mark.clone());
    }
    Ok((transaction, marks, told))
}

/// The rules and the claims that staging a text installed, or found, each with
/// the number of its form.
fn installed(report: &DocumentReport) -> impl Iterator<Item = (usize, &Entity)> {
    let did = |form: &'_ FormReport| form.form;
    let forms = report.forms.iter();
    forms.flat_map(move |form| {
        let at = did(form);
        form.did.iter().filter_map(move |did| match did {
            Did::Installed(_, rule) => Some((at, rule.as_ref()?)),
            Did::Stored(_, rule) => Some((at, rule)),
            Did::Claimed(claim) => Some((at, &claim.this)),
            _ => None,
        })
    })
}

/// Which rule each one that `converted` takes the place of became, as `report`
/// says of staging its text. Dialog finds by it what a person had removed where
/// the device that converted it did not know of that.
fn replaced(converted: &Converted, report: &DocumentReport) -> Vec<Mark> {
    let mut marks = Vec::new();
    for form in &report.forms {
        let mut became = converted.became.iter();
        let became = became.find(|(_, forms)| forms.contains(&form.form));
        let Some(of) = became.and_then(|(rule, _)| rule.parse::<Entity>().ok()) else {
            continue;
        };
        for did in &form.did {
            if let Did::Installed(_, Some(by)) | Did::Stored(_, by) = did {
                marks.push(Mark {
                    of: of.clone(),
                    says: Says::Replaced,
                    said: by.to_string(),
                });
            }
        }
    }
    marks
}

/// Which forms of the text of `of` are of nothing else. Of a concept or a
/// command, called as `names` says, that is its own declaration, and the rule
/// that concludes a concept. Its fields and the rules that read a command may
/// be read by others, and the next text may be without them.
fn alone(
    of: &Origin,
    names: &BTreeMap<String, String>,
    checked: &Checked,
) -> impl Fn(usize) -> bool + use<> {
    let name = match of {
        Origin::Concept(address) | Origin::Command(address) => names.get(address),
        _ => None,
    };
    let name = name.map(|name| name.trim_start_matches(':'));
    let mut declared = checked.declarations().iter();
    let declared = declared.find_map(|declaration| match declaration {
        Declaration::Claim(claim) if Some(claim.claim.the.as_str()) == name => {
            Some(claim.source.index)
        }
        _ => None,
    });
    let (whole, rule) = match of {
        Origin::Concept(_) => (false, true),
        Origin::Command(_) => (false, false),
        _ => (true, false),
    };
    move |form| {
        whole || declared.is_some_and(|declared| form == declared || rule && form == declared + 1)
    }
}

/// `transaction` with the rules at `addresses` uninstalled.
async fn uninstalled<E: MigrateEnv + Reader>(
    branch: &Branch,
    transaction: Transaction<TransactionBatch>,
    analyzer: &Analyzer,
    addresses: Vec<String>,
    env: &E,
) -> Result<Transaction<TransactionBatch>, MigrationError> {
    if addresses.is_empty() {
        return Ok(transaction);
    }
    let forms = addresses.iter().map(|rule| format!("(uninstall {rule})"));
    let text = forms.collect::<Vec<_>>().join("\n");
    let checked = Box::pin(check(analyzer, branch, &text, env)).await?;
    match Box::pin(stage(transaction, analyzer, &checked, env)).await {
        Ok((transaction, _)) => Ok(transaction),
        Err(error) => Err(MigrationError::Stage(error)),
    }
}

/// Whether `relation` is one that tonk works by and no data of anybody's: its
/// routes and elements, the words that say a command, the names of its parts.
fn workings(relation: &str) -> bool {
    const DOMAINS: [&str; 4] = [
        "tonk.dialog",
        "xyz.tonk.element",
        "xyz.tonk.library",
        "xyz.tonk.route",
    ];
    DOMAINS.into_iter().any(|domain| {
        let rest = relation.strip_prefix(domain);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '/']))
    })
}

/// Whether `branch` holds a value of `attribute` that is not among `withdrawn`.
async fn holds<E: Reader>(
    branch: &Branch,
    attribute: &Attribute,
    withdrawn: &[Fact],
    env: &E,
) -> Result<bool, MigrationError> {
    let relation = attribute.relation();
    let held = match relation == attribute.id {
        true => valued(branch, relation, env).await,
        false => facts(branch, relation, env).await,
    };
    let held = held.map_err(MigrationError::Read)?;
    Ok(held.iter().any(|fact| !withdrawn.contains(fact)))
}

/// What `checked` is refused with first.
fn refusal(checked: &Checked) -> Option<String> {
    checked.refusals().next().map(|said| said.message.clone())
}

/// A fact the migration leaves on what it met.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Mark {
    of: Entity,
    says: Says,
    said: String,
}

/// What a [`Mark`] says of what it is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Says {
    /// Why it is kept.
    Kept,
    /// What its text does not carry over.
    Without,
    /// Which text it became.
    Converted,
    /// Which view of the library this one is drawn in place of: its short name
    /// and its full one.
    Changed,
    /// What the space called it on 0.5. Dialog points the name of a concept
    /// at the address it has now, where a rule left to it concludes the
    /// concept, and its fields stay under the one it had.
    Named,
    /// The full name in 0.6 of a concept or a command, `xyz.garden/task`. What
    /// 0.5 stored of its name, `db.name/referent` of `id:task`, leads to the
    /// address this is on: so a link that says the old name finds the new one.
    Became,
    /// How old what a run wrote over a person's value is: see [`text`].
    Aged,
    /// A rule or a claim that a thing is stored as, after which text it became.
    Runs,
    /// The rule that a rule of 0.5 became, by its address. It is on the address
    /// of the one of 0.5, and stays there once that one is gone.
    Replaced,
}

impl Says {
    const ALL: [Self; 9] = [
        Self::Kept,
        Self::Without,
        Self::Converted,
        Self::Changed,
        Self::Named,
        Self::Became,
        Self::Aged,
        Self::Runs,
        Self::Replaced,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Kept => "kept",
            Self::Without => "without",
            Self::Converted => "converted",
            Self::Changed => "changed",
            Self::Named => "named",
            Self::Became => "became",
            Self::Aged => "aged",
            Self::Runs => "runs",
            Self::Replaced => "replaced",
        }
    }
}

impl Mark {
    fn read(fact: Fact) -> Option<Self> {
        let name = fact.the.name().to_string();
        let says = Says::ALL.into_iter().find(|says| says.name() == name)?;
        let Value::String(said) = fact.is else {
            return None;
        };
        Some(Self {
            of: fact.of,
            says,
            said,
        })
    }

    /// The part of its entity that it is of, a view's.
    fn part(&self) -> Option<&str> {
        self.said.rsplit_once(": ").map(|(part, _)| part)
    }

    /// That what is converted as `self` says is stored as `this`.
    fn runs(&self, this: &Entity) -> Self {
        Self {
            of: self.of.clone(),
            says: Says::Runs,
            said: format!("{} {this}", self.said),
        }
    }

    /// That `this` came with what is converted as `self` says, and stays.
    fn with(&self, this: &Entity) -> Self {
        let mut mark = self.runs(this);
        mark.said = format!("{} with {this}", self.said);
        mark
    }

    /// Whether [`Self::with`] made it.
    fn stays(&self) -> bool {
        self.said.contains(" with ")
    }

    /// Whether this is of what goes with the text that `converted` marks.
    fn is_of(&self, converted: &Self) -> bool {
        let this = self.said.strip_prefix(&converted.said);
        self.says == Says::Runs
            && !self.stays()
            && self.of == converted.of
            && this.is_some_and(|this| this.starts_with(' '))
    }

    /// The address of what a mark that [`Self::runs`] made is of.
    fn this(&self) -> Option<String> {
        self.said.rsplit_once(' ').map(|(_, this)| this.to_string())
    }

    /// The rule of 0.5 and the one it became, where this says that.
    fn replaced(&self) -> Option<(Entity, Entity)> {
        let by = (self.says == Says::Replaced).then(|| self.said.parse())?;
        Some((self.of.clone(), by.ok()?))
    }

    /// How old what `fact` was made of is.
    fn age(fact: &Fact, age: u64) -> Self {
        Self {
            of: fact.of.clone(),
            says: Says::Aged,
            said: aged(&fact.the.to_string(), &fact.is, age),
        }
    }

    /// What `marks` say of the values that runs wrote.
    fn aged(marks: &BTreeSet<Self>) -> impl Iterator<Item = (&Entity, &str)> {
        let aged = marks.iter().filter(|mark| mark.says == Says::Aged);
        aged.map(|mark| (&mark.of, mark.said.as_str()))
    }

    fn on(of: &Origin, says: Says, said: impl FnOnce(&str) -> String) -> Option<Self> {
        let (address, part) = match of {
            Origin::View(address, part) | Origin::Fact(address, part) => {
                (address, format!("{part}: "))
            }
            Origin::Concept(address)
            | Origin::Command(address)
            | Origin::Rule(address)
            | Origin::Cell(address)
            | Origin::Route(address)
            | Origin::Attribute(address) => (address, String::new()),
        };
        Some(Self {
            of: address.parse().ok()?,
            says,
            said: said(&part),
        })
    }

    fn kept(of: &Origin, kept: &Kept) -> Option<Self> {
        Self::on(of, Says::Kept, |part| format!("{part}{kept}"))
    }

    fn without(of: &Origin, note: &Note) -> Option<Self> {
        Self::on(of, Says::Without, |part| format!("{part}{note}"))
    }

    fn changed(of: &Origin, converted: &Converted) -> Option<Self> {
        let (short, long) = converted.instead_of.as_ref()?;
        Self::on(of, Says::Changed, |_| format!("{short} {long}"))
    }

    fn converted(of: &Origin, text: &str) -> Option<Self> {
        // What a cell holds says itself whether it is converted.
        if matches!(of, Origin::Cell(_)) {
            return None;
        }
        // Of a route, what it says is the sum of the fact that it became.
        if let Origin::Route(address) = of {
            let (page, path) = route::fact(text)?;
            let said = opened(&page, &path);
            let of = address.parse().ok()?;
            let says = Says::Converted;
            return Some(Self { of, says, said });
        }
        // A move takes away the rules that it converts, and the text of a
        // command is without them on the next device: its declaration, which
        // is said first, is what was made of it.
        let text = match of {
            Origin::Command(_) => {
                let mut lines = text.split_inclusive('\n').scan(0, |end, line| {
                    *end += line.len();
                    Some((*end, line))
                });
                let declared = lines.find(|(_, line)| line.starts_with("(concept "));
                declared.map_or(text, |(end, _)| &text[..end])
            }
            _ => text,
        };
        let sum = Sha256::digest(text.as_bytes());
        let sum: String = sum[..16].iter().map(|byte| format!("{byte:02x}")).collect();
        Self::on(of, Says::Converted, |part| format!("{part}{sum}"))
    }

    fn the(&self) -> Relation {
        relation(DOMAIN, self.says.name())
    }
}

/// A relation of tonk's, whose name is written here.
fn relation(domain: &str, name: &str) -> Relation {
    format!("{domain}/{name}").parse().expect("a relation")
}

impl Statement for Mark {
    fn assert(self, update: &mut impl Update) {
        let the = self.the();
        update.associate(the, self.of, Value::String(self.said), Cardinality::Many);
    }

    fn retract(self, update: &mut impl Update) {
        let the = self.the();
        update.dissociate(the, self.of, Value::String(self.said));
    }
}

/// The fact that a run has gone over the branch.
struct Ran;

impl Ran {
    fn of() -> Entity {
        "tonk:migration".parse().expect("an entity")
    }
}

impl Statement for Ran {
    fn assert(self, update: &mut impl Update) {
        let (the, said) = (relation(DOMAIN, RAN), Value::String("0.6".into()));
        update.associate(the, Self::of(), said, Cardinality::One);
    }

    fn retract(self, update: &mut impl Update) {
        let (the, said) = (relation(DOMAIN, RAN), Value::String("0.6".into()));
        update.dissociate(the, Self::of(), said);
    }
}

/// A fact that names a definition by its address.
struct Naming(Fact);

impl Statement for Naming {
    fn assert(self, update: &mut impl Update) {
        // A space opens on one page, and so does a path.
        let held = match names_the_one(&self.0) {
            true => Cardinality::One,
            false => Cardinality::Many,
        };
        let Fact { the, of, is } = self.0;
        update.associate(the, of, is, held);
    }

    fn retract(self, update: &mut impl Update) {
        let Fact { the, of, is } = self.0;
        update.dissociate(the, of, is);
    }
}

/// What the application records of an install.
struct Recorded(Instruction);

impl Statement for Recorded {
    fn assert(self, update: &mut impl Update) {
        match self.0 {
            Instruction::Assert(Fact { the, of, is }, held) => update.associate(the, of, is, held),
            Instruction::AssertThrough(Fact { the, of, is }, _) => {
                update.associate(the, of, is, Cardinality::One);
            }
            Instruction::Retract(Fact { the, of, is }) => update.dissociate(the, of, is),
        }
    }

    fn retract(self, update: &mut impl Update) {
        match self.0 {
            Instruction::Assert(Fact { the, of, is }, _)
            | Instruction::AssertThrough(Fact { the, of, is }, _) => {
                update.dissociate(the, of, is);
            }
            Instruction::Retract(Fact { the, of, is }) => {
                update.associate(the, of, is, Cardinality::Many);
            }
        }
    }
}

/// A path that opens a page. A page may have several.
struct PagePath {
    page: Entity,
    path: Value,
}

impl Statement for PagePath {
    fn assert(self, update: &mut impl Update) {
        let the = relation(route::DOMAIN, route::PATH);
        update.associate(the, self.page, self.path, Cardinality::Many);
    }

    fn retract(self, update: &mut impl Update) {
        let the = relation(route::DOMAIN, route::PATH);
        update.dissociate(the, self.page, self.path);
    }
}

/// The one value of its place.
struct Settled(Fact);

impl Statement for Settled {
    fn assert(self, update: &mut impl Update) {
        let Fact { the, of, is } = self.0;
        update.associate(the, of, is, Cardinality::One);
    }

    fn retract(self, update: &mut impl Update) {
        let Fact { the, of, is } = self.0;
        update.dissociate(the, of, is);
    }
}
