//! The libraries installed on a branch: which they are, what each install
//! wrote, and the record an install leaves of itself.
//!
//! A library goes in as a commit of its own. The record names that commit's
//! version, and the commit's history says all it wrote, so the next install
//! takes back exactly that. What a person wrote is in other commits, and is
//! never taken back with it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Display;

use base58::{FromBase58 as _, ToBase58 as _};
use dialog_corpus::history::{HistorySelector, Version};
use dialog_corpus::{
    Changes, Entity, Fact, Instruction, Relation, Selector, Statement as _, Value,
};
use dialog_query::{Output as _, Query, Term};
use dialog_repository::Branch;
use futures_util::{StreamExt as _, TryStreamExt as _};
use tonk_schema::domain::seed;
use tonk_schema::{SeedAvailable, SeedInstall, SeedInstalled};

pub use tonk_migration::is_document;

use crate::env::SelectProvider;

/// What a space starts from, by the name its install is recorded under.
pub const SPACE: &str = "/library/core.clj";

/// What a profile starts from, by the name its install is recorded under.
pub const PROFILE: &str = "/library/profile.clj";

/// The library's components, each with an entity that only it states: its
/// documents that a space installs one by one, but for the languages. A
/// person puts one in with `tonk eval table.clj` as well, which records no
/// install.
pub const COMPONENTS: [(&str, &str); 7] = [
    ("code-editor", "tonk:code-editor/language/yaml"),
    ("meta", "id:replica/active-branch"),
    ("notebook", "tonk:notebook/route"),
    ("prose-editor", "tonk:prose"),
    ("table", "tonk:table/sheet"),
    ("tree-inspector", "tonk:tree-inspector/console"),
    ("version-control", "tonk:version-control/head"),
];

/// The relations of an install's record, which say something of the install
/// and nothing of the library.
pub const RECORD: &str = "xyz.tonk.seed/";

/// What a first install records as the one before it.
pub const NONE: &str = "seed:none";

/// The routes the space library pinned to fixed entities before it shipped
/// routes as defaults. Installs that recorded only what changed can have left
/// them, where they read as routes the space wrote.
pub const LEGACY_ROUTES: [&str; 4] = [
    "id:tonk:route/space",
    "id:tonk:route/adhoc",
    "id:tonk:route/artifact",
    "id:tonk:route/directory",
];

/// One install a branch has recorded, with where the library came from.
#[derive(Clone, Debug)]
pub struct Installed {
    /// The seed's entity: the hash of its bytes.
    pub seed: Entity,
    /// Where those bytes were fetched from.
    pub source: String,
    /// The version of the commit that installed it.
    pub version: String,
    /// Whether that commit holds the whole library: the install was recorded
    /// as [`SeedInstall`], and not as releases before that did.
    pub complete: bool,
}

/// Every install `branch` has recorded, those of earlier releases first.
pub async fn installed<Env: SelectProvider>(
    branch: &Branch,
    env: &Env,
) -> Result<Vec<Installed>, String> {
    let failed = |error| format!("{error:?}");
    let earlier: Vec<SeedInstalled> = branch
        .query()
        .select(Query::<SeedInstalled> {
            this: Term::var("this"),
            prior: Term::var("prior"),
            version: Term::var("version"),
        })
        .perform(env)
        .try_vec()
        .await
        .map_err(failed)?;
    let whole: Vec<SeedInstall> = branch
        .query()
        .select(Query::<SeedInstall> {
            this: Term::var("this"),
            prior: Term::var("prior"),
            version: Term::var("version"),
        })
        .perform(env)
        .try_vec()
        .await
        .map_err(failed)?;
    let earlier = earlier.into_iter().map(|at| (at.this, at.version.0, false));
    let whole = whole.into_iter().map(|at| (at.this, at.version.0, true));
    let mut installed = Vec::new();
    for (seed, version, complete) in earlier.chain(whole) {
        let from: Vec<SeedAvailable> = branch
            .query()
            .select(Query::<SeedAvailable> {
                this: Term::from(seed.clone()),
                source: Term::var("source"),
                replaces: Term::var("replaces"),
            })
            .perform(env)
            .try_vec()
            .await
            .map_err(failed)?;
        // Both halves are always written together: one without the other is
        // a record that was damaged.
        let Some(from) = from.into_iter().next() else {
            return Err(format!("seed {seed} records no source"));
        };
        installed.push(Installed {
            seed,
            source: from.source.0,
            version,
            complete,
        });
    }
    Ok(installed)
}

/// The version of every commit that installed a library from `source` on
/// `branch`, in the changelog's order, retired records included: the record
/// of a later install takes the fact away, and the changelog keeps it.
pub async fn versions<Env: SelectProvider>(
    branch: &Branch,
    source: &str,
    env: &Env,
) -> Result<Vec<String>, String> {
    let history = branch.history(env);
    let records = history.select(HistorySelector::All);
    tokio::pin!(records);
    let mut sources: HashMap<String, String> = HashMap::new();
    let mut versions: Vec<(String, String)> = Vec::new();
    while let Some(record) = records.next().await {
        let (_, record) = record.map_err(unread("library install history"))?;
        if !record.is_assertion() {
            continue;
        }
        let claim = record.claim();
        match (claim.the.as_str(), &claim.is) {
            ("xyz.tonk.seed/source", Value::String(source)) => {
                sources.insert(claim.of.to_string(), source.clone());
            }
            ("xyz.tonk.seed/version" | "xyz.tonk.seed/install-version", Value::String(version)) => {
                versions.push((claim.of.to_string(), version.clone()))
            }
            _ => {}
        }
    }
    let of = |seed: &String| sources.get(seed).is_some_and(|recorded| recorded == source);
    let versions = versions.into_iter().filter(|(seed, _)| of(seed));
    Ok(versions.map(|(_, version)| version).collect())
}

/// Of `library`, the facts a library from `source` being installed again on
/// `branch` stores, the data that the space has made its own since: a text a
/// person wrote over, or one they took away. The install leaves these out, and
/// what they made stands.
///
/// What an install took back itself is no person's doing: a library may say
/// again what the one before it no longer said.
pub async fn yielding<Env: SelectProvider>(
    branch: &Branch,
    source: &str,
    library: &[Fact],
    env: &Env,
) -> Result<Vec<Fact>, String> {
    let Brought {
        mut facts,
        versions,
        taken,
    } = brought(branch, source, env).await?;
    // An install is staged right after the commit that takes the last one back.
    let by_install = |version: &Version| {
        let next = Version::new(version.origin, version.edition.successor());
        versions.contains(&next)
    };
    facts.retain(|fact| {
        let taken = taken.get(&said(&fact.the, &fact.of, &fact.is));
        !taken.is_some_and(by_install)
    });
    let theirs = tonk_migration::yielding(branch, library, &facts, env).await;
    theirs.map_err(unread("what the space made its own"))
}

/// What the installs from one source brought to a branch.
struct Brought {
    /// Every fact that one of them wrote.
    facts: Vec<Fact>,
    /// The versions of their commits.
    versions: HashSet<Version>,
    /// Who took each fact of the branch away last.
    taken: HashMap<String, Version>,
}

async fn brought<Env: SelectProvider>(
    branch: &Branch,
    source: &str,
    env: &Env,
) -> Result<Brought, String> {
    let source = successor(source);
    let history = branch.history(env);
    let records = history.select(HistorySelector::All);
    tokio::pin!(records);
    let mut sources = HashMap::new();
    let mut installs = Vec::new();
    // The changelog is in the order of versions.
    let mut taken = HashMap::new();
    while let Some(record) = records.next().await {
        let (version, record) = record.map_err(unread("library install history"))?;
        let claim = record.claim();
        if !record.is_assertion() {
            taken.insert(said(&claim.the, &claim.of, &claim.is), version);
            continue;
        }
        match (claim.the.as_str(), &claim.is) {
            ("xyz.tonk.seed/source", Value::String(source)) => {
                sources.insert(claim.of.to_string(), successor(source));
            }
            ("xyz.tonk.seed/version" | "xyz.tonk.seed/install-version", Value::String(version)) => {
                installs.push((claim.of.to_string(), version.clone()))
            }
            _ => {}
        }
    }
    installs.retain(|(seed, _)| sources.get(seed) == Some(&source));
    let versions = installs.iter().map(|(_, version)| decode_version(version));
    let versions = versions.flatten().collect();
    let mut facts = Vec::new();
    for (_, version) in &installs {
        facts.extend(written(branch, version, env).await?);
    }
    Ok(Brought {
        facts,
        versions,
        taken,
    })
}

fn said(the: &Relation, of: &Entity, is: &Value) -> String {
    format!("{the} {of} {is:?}")
}

/// Every fact the commit at `version` wrote on `branch`.
pub async fn written<Env: SelectProvider>(
    branch: &Branch,
    version: &str,
    env: &Env,
) -> Result<Vec<Fact>, String> {
    let Some(at) = decode_version(version) else {
        return Err(format!("seed version '{version}' does not decode"));
    };
    let history = branch.history(env);
    let records = history.select(at);
    tokio::pin!(records);
    let mut facts = Vec::new();
    while let Some(record) = records.next().await {
        let (_, record) = record.map_err(unread("seed history"))?;
        if record.is_assertion() {
            let claim = record.claim();
            facts.push(Fact {
                the: claim.the.clone(),
                of: claim.of.clone(),
                is: claim.is.clone(),
            });
        }
    }
    Ok(facts)
}

/// Every fact of `entities` on `branch`.
pub async fn standing<Env: SelectProvider>(
    branch: &Branch,
    entities: &[&str],
    env: &Env,
) -> Result<Vec<Fact>, String> {
    let mut facts = Vec::new();
    for entity in entities {
        let of: Entity = entity
            .parse()
            .map_err(|error| format!("'{entity}' is not an entity: {error}"))?;
        let found = branch.claims().select(Selector::new().of(of)).perform(env);
        let found = found.await.map_err(unread("facts"))?;
        tokio::pin!(found);
        while let Some(fact) = found.next().await {
            let fact = fact.map_err(unread("a fact"))?.to_owned();
            facts.push(fact.map_err(|error| format!("read a fact: {error:?}"))?);
        }
    }
    Ok(facts)
}

fn unread<E: Display>(what: &str) -> impl Fn(E) -> String + '_ {
    move |error| format!("read {what}: {error}")
}

/// What an earlier release's installs of tonk's own libraries wrote on
/// `branch`, each fact once. Not what a person's own seed did, which is
/// theirs, nor what is said of `subject`, the space itself: its first install
/// carried its name beside the library.
pub async fn withdrawn<Env: SelectProvider>(
    branch: &Branch,
    installed: &[Installed],
    subject: &str,
    env: &Env,
) -> Result<Vec<Fact>, String> {
    let ours: HashSet<&str> = installed
        .iter()
        .map(|install| install.source.as_str())
        .filter(|source| is_shipped(source))
        .collect();
    let mut facts = Vec::new();
    for source in &ours {
        for version in versions(branch, source, env).await? {
            facts.extend(written(branch, &version, env).await?);
        }
    }
    if !ours.is_empty() {
        facts.extend(standing(branch, &LEGACY_ROUTES, env).await?);
    }
    let mut seen = HashSet::new();
    facts.retain(|fact| {
        let own = fact.of.to_string() == subject || fact.the.as_str().starts_with(RECORD);
        !own && seen.insert((
            fact.the.to_string(),
            fact.of.to_string(),
            format!("{:?}", fact.is),
        ))
    });
    Ok(facts)
}

/// The retractions that withdraw every install recorded on `branch`. Where a
/// library came from stays: that is true of one that runs no more.
pub async fn unrecorded<Env: SelectProvider>(
    branch: &Branch,
    env: &Env,
) -> Result<Vec<Instruction>, String> {
    let names = ["prior", "version", "install-version"];
    let mut retractions = Vec::new();
    for install in installed(branch, env).await? {
        let of = install.seed.to_string();
        for fact in standing(branch, &[&of], env).await? {
            let name = fact.the.as_str().strip_prefix(RECORD);
            if name.is_some_and(|name| names.contains(&name)) {
                retractions.push(Instruction::Retract(fact));
            }
        }
    }
    Ok(retractions)
}

/// Of `library`, the facts a library from `source` being installed on `branch`
/// stores, those that draw a view the space has its own of. The library goes
/// in whole, as its other views may place that one, and these are retracted in
/// the commit after it, so that the space's is the one that draws.
///
/// A conversion says which those are. In a space of this release they are
/// where an install brought a rule, none that one brought stands, and another
/// does: a person wrote it in its place.
pub async fn given_way<Env: SelectProvider>(
    branch: &Branch,
    source: &str,
    library: &[Fact],
    env: &Env,
) -> Result<Vec<Fact>, String> {
    let changed = tonk_migration::changed(branch, env);
    let mut changed = changed.await.map_err(unread("changed views"))?;
    let mut shipped: BTreeMap<String, BTreeSet<Entity>> = BTreeMap::new();
    for fact in brought(branch, source, env).await?.facts {
        if let Some(relation) = derived(&fact) {
            shipped.entry(relation).or_default().insert(fact.of);
        }
    }
    let ships: BTreeSet<String> = library.iter().filter_map(derived).collect();
    for relation in ships {
        let Some(shipped) = shipped.get(&relation) else {
            continue;
        };
        if changed.iter().any(|view| view.relation == relation) {
            continue;
        }
        let rules = deriving(branch, &relation, env).await?;
        if !rules.is_empty() && rules.is_disjoint(shipped) {
            changed.push(tonk_migration::Changed {
                name: relation.clone(),
                relation,
                rules,
            });
        }
    }
    let beside = tonk_migration::beside(library, &changed);
    Ok(beside.into_iter().cloned().collect())
}

const DERIVES: &str = "dialog.rule/derives";

/// The relation that `fact` says a rule derives.
fn derived(fact: &Fact) -> Option<String> {
    match &fact.is {
        Value::Entity(on) if fact.the.as_str() == DERIVES => {
            on.as_str().strip_prefix("on:").map(str::to_owned)
        }
        _ => None,
    }
}

/// The rules on `branch` that derive `relation`.
async fn deriving<Env: SelectProvider>(
    branch: &Branch,
    relation: &str,
    env: &Env,
) -> Result<BTreeSet<Entity>, String> {
    let unread = "the rules of a view";
    let on = format!("on:{relation}").parse::<Entity>();
    let on = on.map_err(self::unread(unread))?;
    let the = DERIVES.parse().map_err(self::unread(unread))?;
    let select = Selector::new().the(the).is(Value::Entity(on));
    let found = branch.claims().select(select).to_owned().perform(env).await;
    let found = found.map_err(self::unread(unread))?;
    let found: Vec<Fact> = found.try_collect().await.map_err(self::unread(unread))?;
    Ok(found.into_iter().map(|fact| fact.of).collect())
}

/// Whether `source` names a library this application ships, and not the
/// address of a person's own.
pub fn is_shipped(source: &str) -> bool {
    source.starts_with("/library/")
}

/// Whether the library of every space or profile brings the document at
/// `source`. It is recorded with that library, never as an install of its
/// own: that one would be taken for the space's main one.
pub fn is_brought(source: &str) -> bool {
    let file = source.strip_prefix("/library/");
    let parts = || tonk_library::SPACE.iter().chain(tonk_library::PROFILE);
    file.is_some_and(|file| parts().any(|part| *part == file))
}

/// What the library an earlier release installed from `source` is called now:
/// `/library/table.yaml` is `/library/table.clj`.
pub fn successor(source: &str) -> String {
    match source.strip_suffix(".yaml") {
        Some(name) if is_shipped(source) => format!("{name}.clj"),
        _ => source.to_owned(),
    }
}

/// The seed `text`, a library whole, is recorded as: `seed:` and its hash.
///
/// The hash is the identity, so two devices that install the same text derive
/// the same entity and agree.
pub fn seed(text: &str) -> String {
    format!("seed:{}", blake3::hash(text.as_bytes()).to_hex())
}

/// The record of an install of `seed` from `source` at `version`, in the
/// place of `prior`.
///
/// A profile's library is recorded as [`SeedInstalled`], as it always was. A
/// space's never is: releases from before read only that to find the install
/// to upgrade, so one of them leaves a space recorded this way alone.
pub fn record(seed: &str, source: &str, prior: &str, version: &Version) -> Vec<Instruction> {
    let (Ok(this), Ok(prior)) = (seed.parse::<Entity>(), prior.parse::<Entity>()) else {
        dialog_common::log!("seed record: '{seed}' or '{prior}' is not an entity");
        return Vec::new();
    };
    let version = encode_version(version);
    let mut changes = Changes::new();
    SeedAvailable {
        this: this.clone(),
        source: seed::Source(source.to_owned()),
        replaces: seed::Replaces(prior.clone()),
    }
    .assert(&mut changes);
    let prior = seed::Prior(prior);
    match source {
        PROFILE => SeedInstalled {
            this,
            prior,
            version: seed::Version(version),
        }
        .assert(&mut changes),
        _ => SeedInstall {
            this,
            prior,
            version: seed::InstallVersion(version),
        }
        .assert(&mut changes),
    }
    changes.into_instructions()
}

/// A revision's version, as a record keeps it: its key bytes, which lead
/// back to it, where its entity is a hash that doesn't.
pub fn encode_version(version: &Version) -> String {
    version.key_bytes().to_base58()
}

/// The inverse of [`encode_version`].
pub fn decode_version(encoded: &str) -> Option<Version> {
    Version::from_key_bytes(&encoded.from_base58().ok()?).ok()
}
