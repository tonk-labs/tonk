//! The one move of a branch from what 0.5 stored to what 0.6 does.
//!
//! [`tonk_migration`] makes it, in one publish. Here is what it needs of
//! tonk: the library that goes in the place of the earlier one, what the
//! earlier one wrote, and the record of the install.

use crate::refusal::Newer;
use crate::trial::admitted;
use dialog_capability::Did;
use std::collections::HashSet;
use std::pin::Pin;

use async_trait::async_trait;
use dialog_capability::access::AuthorizeError;
use dialog_common::{ConditionalSend, ConditionalSync};
use dialog_corpus::{DialogCorpusError, Entity, Fact, Instruction, Relation, Selector, Value};
use dialog_notation::Analyzer;
use dialog_repository::{Branch, CommitError, Download};
use futures_util::StreamExt as _;
use tonk_migration::{
    Install, Library, MigrationError, Report, Standing, migrate, needed, standing,
};

use crate::env::{CommitProvider, PullProvider, SelectProvider};
use crate::error::ReactorError;
use crate::installs::{self, Installed};

/// Where the text of the libraries tonk ships is read from.
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait Libraries: ConditionalSend + ConditionalSync {
    /// The library at `source`, a name under `/library/`, whole: what it
    /// includes is in it.
    async fn text(&self, source: &str) -> Result<String, String>;

    /// Whether the person asked for what an earlier release wrote in the
    /// space `subject` to be moved (see [`crate::trial`]). Whoever carries
    /// the libraries has to answer it.
    fn converts(&self, subject: &Did) -> bool;
}

/// The library in this binary: what a program without an origin to read it
/// from moves a branch with.
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl Libraries for tonk_library::Bundled {
    async fn text(&self, source: &str) -> Result<String, String> {
        let name = source.strip_prefix("/library/").unwrap_or(source);
        let files = match source {
            installs::SPACE => tonk_library::SPACE,
            installs::PROFILE => tonk_library::PROFILE,
            _ => &[name],
        };
        let texts: Option<Vec<&str>> = files
            .iter()
            .map(|file| tonk_library::document(file))
            .collect();
        let text = texts.ok_or_else(|| format!("the library has no {source}"))?;
        let whole = tonk_library::include(&text.join("\n"), &tonk_library::root(), self).await;
        whole.map(|whole| whole.text).map_err(|missing| {
            let first = missing.first().map(|missing| missing.message.as_str());
            format!("{source} is not whole: {}", first.unwrap_or_default())
        })
    }

    fn converts(&self, _: &Did) -> bool {
        false
    }
}

/// No library: what a reactor has until it is given one. A branch that holds
/// one of an earlier release is not moved then, for it would be left without.
pub(crate) struct NoLibraries;

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl Libraries for NoLibraries {
    async fn text(&self, source: &str) -> Result<String, String> {
        Err(format!("nothing here ships {source}"))
    }

    fn converts(&self, _: &Did) -> bool {
        false
    }
}

/// What moving a branch asks of its environment.
pub trait MoveProvider: SelectProvider + CommitProvider + PullProvider {}
impl<T: SelectProvider + CommitProvider + PullProvider> MoveProvider for T {}

/// Whether `branch` can neither be read nor written by this release before it
/// is moved. The device's own records and the head's root say it.
pub(crate) async fn is_shut<Env: MoveProvider>(
    branch: &Branch,
    env: &Env,
) -> Result<bool, ReactorError> {
    Ok(branch.needs_migration(env).await?)
}

/// Whether `branch` holds anything an earlier release wrote that this one
/// reads otherwise. This reads the definitions it holds, and fails where they
/// can't be read, so it is not to be waited for where [`is_shut`] is enough.
pub(crate) async fn is_due<Env: MoveProvider>(
    branch: &Branch,
    env: &Env,
) -> Result<bool, ReactorError> {
    needed(branch, env).await.map_err(unasked)
}

/// Whether `branch` is one of this release that something of an earlier one
/// came to late, by an import or from another device. It works without that
/// being moved.
pub(crate) async fn is_late<Env: MoveProvider>(
    branch: &Branch,
    env: &Env,
) -> Result<bool, ReactorError> {
    let standing = standing(branch, env).await.map_err(unasked)?;
    Ok(standing == Standing::Late && !branch.needs_migration(env).await?)
}

/// What moving that came to: a failure is only said, and tried again when the
/// branch is opened next.
pub(crate) fn late(branch: &Branch, moved: Result<Option<Report>, ReactorError>) -> Option<Report> {
    moved.unwrap_or_else(|error| {
        dialog_common::log!(
            "what came late to branch '{}' from an earlier release is not moved: {error}",
            branch.name()
        );
        None
    })
}

/// Why it is not known what a branch holds. What was read from its store keeps
/// its type: a block that is missing is no fault of the move's.
fn unasked(error: MigrationError) -> ReactorError {
    match error {
        MigrationError::Commit(error) => error.into(),
        MigrationError::Read(error) => match error.downcast::<DialogCorpusError>() {
            Ok(error) => CommitError::Fact(*error).into(),
            Err(error) => failed(error),
        },
        error => failed(error),
    }
}

fn failed(error: impl std::fmt::Display) -> ReactorError {
    ReactorError::Upgrade {
        reason: error.to_string(),
    }
}

/// How often a move begins again over what another writer published while it
/// ran.
const ATTEMPTS: usize = 4;

/// Move `branch`, if it has to be, with the libraries read from `libraries`.
/// Nothing is pulled: see [`catch_up`].
pub(crate) fn relocate<'a, Env: MoveProvider>(
    branch: &'a Branch,
    libraries: &'a dyn Libraries,
    env: &'a Env,
) -> Moving<'a> {
    Box::pin(run(branch, libraries, env))
}

/// A move under way. A type of its own, for what it borrows is known to it
/// and need not be worked out by whoever sends it to another thread.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type Moving<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Report>, ReactorError>> + Send + 'a>>;
/// A move under way.
#[cfg(target_arch = "wasm32")]
pub(crate) type Moving<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Report>, ReactorError>> + 'a>>;

async fn run<Env: MoveProvider>(
    branch: &Branch,
    libraries: &dyn Libraries,
    env: &Env,
) -> Result<Option<Report>, ReactorError> {
    for attempt in 1.. {
        if !is_due(branch, env).await? {
            return Ok(None);
        }
        // One that is of this release already has nothing left to ask.
        if !is_late(branch, env).await? {
            admitted(libraries, branch.of())?;
        }
        let install = Prepared::for_branch(branch, libraries, env).await?;
        let analyzer = Analyzer::new().map_err(failed)?;
        let analyzer = analyzer.with_policies(tonk_document::policies());
        let texts: Vec<Library<'_>> = install.libraries();
        let record = |source: &str, version: &_| install.record(source, version);
        let replacing = Install {
            libraries: &texts,
            withdraw: &install.withdraw,
            record: &record,
        };
        let moved = migrate(branch, &replacing, &analyzer, env);
        match moved.await {
            Ok(report) => return Ok(report),
            // Another tab, or a sync, moved the head: what it published is
            // asked again.
            Err(MigrationError::Commit(error))
                if attempt < ATTEMPTS && error.to_string().contains("Version mismatch") =>
            {
                branch.refresh(env).await.map_err(failed)?;
            }
            Err(MigrationError::Commit(error)) => return Err(error.into()),
            Err(error) => return Err(failed(error)),
        }
    }
    unreachable!("the last attempt returns")
}

/// What names the page a space opens on.
const HOME: &str = "id:tonk/space";

/// The page a space of the earlier release opens on until it is given another.
const BLANK: &str = "tonk:blank";

/// What goes in the place of what the earlier release installed.
#[derive(Default)]
struct Prepared {
    /// Each library's source, the seed it is recorded as, its text for the
    /// move, and the seed it takes the place of.
    libraries: Vec<Prepare>,
    withdraw: Vec<Fact>,
    /// The retractions of the earlier records, written with the first record.
    unrecorded: Vec<Instruction>,
}

struct Prepare {
    source: String,
    seed: String,
    text: String,
    prior: String,
}

impl Prepared {
    async fn for_branch<Env: MoveProvider>(
        branch: &Branch,
        libraries: &dyn Libraries,
        env: &Env,
    ) -> Result<Self, ReactorError> {
        let installed = installs::installed(branch, env).await.map_err(failed)?;
        // A branch no library was ever put in, a space's `meta` say, gets none.
        if installed.is_empty() && !defines(branch, env).await? {
            return Ok(Self::default());
        }
        let withdraw = installs::withdrawn(branch, &installed, branch.of().as_ref(), env);
        let mut withdraw = withdraw.await.map_err(failed)?;
        // The command line tool records no install, so what its library wrote
        // isn't known to be the library's. The page it opens on has another
        // name now, and one that still names the old one would open on none.
        let blank = installs::standing(branch, &[HOME], env).await;
        withdraw.extend(blank.map_err(failed)?.into_iter().filter(|fact| {
            fact.the.as_str() == "db.name/referent"
                && matches!(&fact.is, Value::Entity(page) if page.as_str() == BLANK)
        }));
        let unrecorded = installs::unrecorded(branch, env).await.map_err(failed)?;
        let mut sources = sources(&installed, is_profile(branch, &installed, env).await?);
        for (component, only) in installs::COMPONENTS {
            let source = format!("/library/{component}.clj");
            let known = sources.iter().any(|(known, _)| *known == source);
            let stands = installs::standing(branch, &[only], env).await;
            if !known && !stands.map_err(failed)?.is_empty() {
                sources.push((source, installs::NONE.to_owned()));
            }
        }
        let mut prepared = Vec::new();
        for (source, prior) in sources {
            let text = libraries.text(&source).await.map_err(failed)?;
            prepared.push(Prepare {
                seed: installs::seed(&text),
                text: stated(&text, branch, &withdraw, env).await?,
                source,
                prior,
            });
        }
        Ok(Self {
            libraries: prepared,
            withdraw,
            unrecorded,
        })
    }

    fn libraries(&self) -> Vec<Library<'_>> {
        let each = self.libraries.iter();
        each.map(|library| Library {
            source: &library.source,
            text: &library.text,
        })
        .collect()
    }

    fn record(&self, source: &str, version: &dialog_corpus::history::Version) -> Vec<Instruction> {
        let at = |library: &Prepare| library.source == source;
        let Some(at) = self.libraries.iter().position(at) else {
            return Vec::new();
        };
        let Prepare { seed, prior, .. } = &self.libraries[at];
        let mut record = installs::record(seed, source, prior, version);
        if at == 0 {
            record.extend(self.unrecorded.iter().cloned());
        }
        record
    }
}

/// The libraries that take the place of `installed`, the main one first, each
/// with the seed it follows. A space seeded from a person's own address gets
/// tonk's library too: what that seed holds is the person's, and converted.
fn sources(installed: &[Installed], profile: bool) -> Vec<(String, String)> {
    let main = match profile {
        true => installs::PROFILE,
        false => installs::SPACE,
    };
    let mut sources = vec![(main.to_owned(), installs::NONE.to_owned())];
    for install in installed {
        let source = match installs::is_shipped(&install.source) {
            true => installs::successor(&install.source),
            false => main.to_owned(),
        };
        if source != main && installs::is_brought(&source) {
            continue;
        }
        let prior = install.seed.to_string();
        match sources.iter_mut().find(|(known, _)| *known == source) {
            Some((_, follows)) if follows == installs::NONE => *follows = prior,
            Some(_) => {}
            None => sources.push((source, prior)),
        }
    }
    sources
}

/// Whether the library `branch` holds is a profile's: by its record, or where
/// there is none, by the names only a profile's library gives.
async fn is_profile<Env: MoveProvider>(
    branch: &Branch,
    installed: &[Installed],
    env: &Env,
) -> Result<bool, ReactorError> {
    let successors = installed.iter();
    let mut successors = successors.map(|install| installs::successor(&install.source));
    if !installed.is_empty() {
        return Ok(successors.any(|source| source == installs::PROFILE));
    }
    let names = ["id:hub-collection", "id:account/active"];
    let only = installs::standing(branch, &names, env).await;
    Ok(!only.map_err(failed)?.is_empty())
}

/// Whether `branch` holds a definition as the earlier release stored it.
async fn defines<Env: MoveProvider>(branch: &Branch, env: &Env) -> Result<bool, ReactorError> {
    let the: Relation = "db.attribute/id".parse().map_err(failed)?;
    Ok(!found(branch, Selector::new().the(the), env)
        .await?
        .is_empty())
}

async fn found<Env: MoveProvider>(
    branch: &Branch,
    selector: Selector<dialog_corpus::selector::Constrained>,
    env: &Env,
) -> Result<Vec<Fact>, ReactorError> {
    let facts = branch.claims().select(selector).perform(env).await;
    let facts = facts.map_err(failed)?;
    tokio::pin!(facts);
    let mut found = Vec::new();
    while let Some(fact) = facts.next().await {
        let fact = fact.map_err(failed)?.to_owned();
        found.push(fact.map_err(|error| failed(format!("{error:?}")))?);
    }
    Ok(found)
}

/// `text` with the defaults it sends as commands stated as facts. No rule
/// runs in a move, so the commands would write nothing, and the space would
/// open on nothing. As by their rules, a default the space has set otherwise
/// is left out: what stands and is not among `withdraw` is the space's.
async fn stated<Env: MoveProvider>(
    text: &str,
    branch: &Branch,
    withdraw: &[Fact],
    env: &Env,
) -> Result<String, ReactorError> {
    let leaves: HashSet<(String, String, String)> = withdraw.iter().map(identity).collect();
    let own = |facts: Vec<Fact>| facts.iter().any(|fact| !leaves.contains(&identity(fact)));
    let mut stated = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let Some(default) = Shipped::read(line)? else {
            stated.push_str(line);
            continue;
        };
        let set = match &default {
            Shipped::Route { path, .. } => {
                let the: Relation = "xyz.tonk.route/path".parse().map_err(failed)?;
                let path = Value::String((*path).to_owned());
                found(branch, Selector::new().the(the).is(path), env).await?
            }
            Shipped::Name { of, .. } => {
                let the: Relation = "db.name/referent".parse().map_err(failed)?;
                let of: Entity = of.parse().map_err(failed)?;
                found(branch, Selector::new().the(the).of(of), env).await?
            }
        };
        if !own(set) {
            stated.push_str(&default.fact());
        }
    }
    Ok(stated)
}

fn identity(fact: &Fact) -> (String, String, String) {
    let is = format!("{:?}", fact.is);
    (fact.the.to_string(), fact.of.to_string(), is)
}

/// A default a library sends as a command, on a line of its own.
#[derive(Debug, PartialEq)]
enum Shipped<'a> {
    /// `(assert (ENTITY :seed/route! {:path "PATH" :concept CONCEPT}))`
    Route {
        of: &'a str,
        path: &'a str,
        concept: &'a str,
    },
    /// `(assert (ENTITY :seed/name! {:entity ENTITY}))`
    Name { of: &'a str, entity: &'a str },
}

impl<'a> Shipped<'a> {
    /// The default `line` sends, if it sends one. A command of a library's
    /// that is written otherwise is refused, not passed over: what it says
    /// would be missing from every space that moves.
    fn read(line: &'a str) -> Result<Option<Self>, ReactorError> {
        let form = line.trim();
        let Some(said) = form.strip_prefix("(assert (") else {
            return Ok(None);
        };
        let Some((of, said)) = said.split_once(' ') else {
            return Ok(None);
        };
        let Some((command, _)) = said.split_once(' ') else {
            return Ok(None);
        };
        if !command.ends_with('!') {
            return Ok(None);
        }
        let route = || {
            let said = said.strip_prefix(":seed/route! {:path \"")?;
            let (path, said) = said.split_once("\" :concept ")?;
            let concept = said.strip_suffix("}))")?;
            Some(Self::Route { of, path, concept })
        };
        let name = || {
            let said = said.strip_prefix(":seed/name! {:entity ")?;
            let entity = said.strip_suffix("}))")?;
            Some(Self::Name { of, entity })
        };
        let default = route().or_else(name);
        default.map(Some).ok_or_else(|| {
            failed(format!(
                "a command in the library is not one a move can state: {form}"
            ))
        })
    }

    fn fact(&self) -> String {
        match self {
            Self::Route { of, path, concept } => {
                format!("(assert ({of} :route/path \"{path}\" :route/concept {concept}))\n")
            }
            Self::Name { of, entity } => format!("(assert ({of} :name/referent {entity}))\n"),
        }
    }
}

/// Bring `branch` up to where its upstream stands, before it moves, and send
/// nothing. A rule another device deleted, or an edit it made, is then here
/// and not brought back or written over by a move made without it.
///
/// A branch with no upstream has nobody to agree with. Nor has one this
/// device's access to was revoked: nothing it holds can reach another, and
/// waiting would keep the space shut for ever. Everything else is waited for
/// ([`ReactorError::Waits`]): a server that doesn't answer, and one that has
/// no proof for this device, since the proof may still come. Waiting is not
/// enough where a later release moved the space there: that takes an update
/// ([`ReactorError::NewerFormat`]).
pub(crate) async fn catch_up<Env: MoveProvider>(
    branch: &Branch,
    download: Download,
    env: &Env,
) -> Result<(), ReactorError> {
    if tonk_account::peer::upstream(branch).is_none() {
        return Ok(());
    }
    let pulled = async {
        let prepared = branch.pull(download).prepare(env).await?;
        prepared.commit(env).await
    };
    match pulled.await {
        Ok(_) => Ok(()),
        Err(error) => waits(branch, error.into()),
    }
}

/// What a pull before a move that failed with `error` means for the move.
pub(crate) fn waits(branch: &Branch, error: ReactorError) -> Result<(), ReactorError> {
    if let Some(newer) = Newer::of(&error) {
        return Err(newer.error(branch));
    }
    let refusal = crate::refusal::authorization_reason(&error);
    if matches!(refusal, Some(AuthorizeError::Revoked { .. })) {
        dialog_common::log!(
            "'{}' moves by itself: this device's access was revoked ({error})",
            branch.name()
        );
        return Ok(());
    }
    Err(ReactorError::Waits {
        refused: refusal.is_some(),
        reason: error.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a space's own library brings is recorded with it alone, also
    /// where the earlier release recorded it as an install of its own.
    #[test]
    fn it_records_no_install_of_what_the_library_brings() {
        for (component, _) in installs::COMPONENTS {
            let source = format!("/library/{component}.clj");
            assert!(!installs::is_brought(&source), "{source}");
        }
        let installed = |name: &str, seed: &str| Installed {
            seed: seed.parse().unwrap(),
            source: format!("/library/{name}.yaml"),
            version: String::new(),
            complete: true,
        };
        let all = [
            installed("issue", "seed:1"),
            installed("table", "seed:2"),
            installed("tasks", "seed:3"),
            installed("core", "seed:4"),
        ];
        let expected = [
            (installs::SPACE, "seed:4"),
            ("/library/table.clj", "seed:2"),
        ];
        let expected = expected.map(|(source, prior)| (source.to_owned(), prior.to_owned()));
        assert_eq!(sources(&all, false), expected);
    }
}
