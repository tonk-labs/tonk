//! The one move of a branch from what 0.5 stored to what 0.6 does.
//!
//! [`tonk_migration`] makes it, in one publish. Here is what it needs of
//! tonk: the library that goes in the place of the earlier one, what the
//! earlier one wrote, and the record of the install.

use crate::refusal::Newer;
use crate::trial::{Asked, admitted};
use dialog_capability::Did;
use std::collections::HashSet;
use std::fmt::Debug;
use std::pin::{Pin, pin};

use async_trait::async_trait;
use dialog_common::time::{Duration, sleep};
use dialog_common::{ConditionalSend, ConditionalSync};
use dialog_corpus::{DialogCorpusError, Entity, Fact, Instruction, Relation, Selector, Value};
use dialog_effects::Rejection;
use dialog_notation::Analyzer;
use dialog_repository::{
    Branch, CommitError, Download, FetchError, FetchRemoteBranchError, PublishError, PullError,
    PushError, SyncError,
};
use futures_util::StreamExt as _;
use futures_util::future::{Either, select};
use tonk_account::customer::awaits_activation;
use tonk_migration::{
    Install, Library, MigrationError, Report, is_unconverted, migrate, migrate_and_push, needed,
};

use crate::env::{CommitProvider, PullProvider, PushProvider, SelectProvider};
use crate::error::ReactorError;
use crate::installs::{self, Installed};

pub(crate) mod before;

/// Where the text of the libraries tonk ships is read from.
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait Libraries: ConditionalSend + ConditionalSync {
    /// The library at `source`, a name under `/library/`, whole: what it
    /// includes is in it.
    async fn text(&self, source: &str) -> Result<String, String>;

    /// Whether the person asked for what an earlier release wrote in the
    /// branch `asked` is about to be moved (see [`crate::trial`]). Whoever
    /// carries the libraries has to answer it.
    fn converts(&self, asked: &Asked) -> bool;

    /// Whether whoever carries the libraries can ask a person whether a
    /// branch they paused may send its move ([`ReactorError::Paused`]). It
    /// is not sent before they said so then.
    fn asks_before_sending(&self) -> bool {
        false
    }

    /// Whether a branch nobody asked to move is moved all the same once another
    /// device has moved it at its server. A trial doesn't ask the server, for it
    /// would keep the answer beside what an earlier release stored.
    fn goes_along(&self) -> bool {
        crate::trial::build() == crate::trial::Build::Release
    }

    /// What a refusal ends in: how the one who reads it asks for the move.
    fn asking(&self) -> &str {
        crate::trial::ASKING
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl Libraries for &dyn Libraries {
    async fn text(&self, source: &str) -> Result<String, String> {
        (**self).text(source).await
    }

    fn converts(&self, asked: &Asked) -> bool {
        (**self).converts(asked)
    }

    fn asks_before_sending(&self) -> bool {
        (**self).asks_before_sending()
    }

    fn goes_along(&self) -> bool {
        (**self).goes_along()
    }

    fn asking(&self) -> &str {
        (**self).asking()
    }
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

    fn converts(&self, _: &Asked) -> bool {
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

    fn converts(&self, _: &Asked) -> bool {
        false
    }
}

/// What moving a branch asks of its environment.
pub trait MoveProvider: SelectProvider + CommitProvider + PullProvider + PushProvider {}
impl<T: SelectProvider + CommitProvider + PullProvider + PushProvider> MoveProvider for T {}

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

/// Whether an earlier release wrote `branch`, and nothing has moved it.
pub(crate) async fn is_earlier<Env: MoveProvider>(
    branch: &Branch,
    env: &Env,
) -> Result<bool, ReactorError> {
    let earlier = tonk_migration::is_earlier(branch, env).await;
    earlier.map_err(unasked)
}

/// Refuse to move `branch` where that is for its person to ask: an earlier
/// release made it. One of this release that a device brought back in the
/// layout of an earlier one is moved unasked, for nothing can be written to it
/// before.
pub(crate) async fn may_move<Env: MoveProvider>(
    branch: &Branch,
    libraries: &dyn Libraries,
    env: &Env,
) -> Result<(), ReactorError> {
    let Err(refused) = admitted(libraries, &Asked::of(branch)) else {
        return Ok(());
    };
    let asks = is_unconverted(branch, env).await.map_err(unasked)?;
    if asks { Err(refused) } else { Ok(()) }
}

/// How long a server is asked whether a space was moved there already, before
/// its person is asked whether to move it.
const MOVED_WAIT: Duration = Duration::from_secs(2);

/// Whether the upstream of `branch` holds what this release wrote: another
/// device has moved the space for everyone, so nothing is left to ask about.
/// `false` where it can't be told soon.
pub(crate) async fn is_moved_there<Env: MoveProvider>(branch: &Branch, env: &Env) -> bool {
    if tonk_account::peer::upstream(branch).is_none() {
        return false;
    }
    let asked = pin!(branch.fetch().perform(env));
    let limit = pin!(sleep(MOVED_WAIT));
    let Either::Left((Ok(heads), _)) = select(asked, limit).await else {
        return false;
    };
    let mut heads = heads.iter().filter_map(|fetched| fetched.revision.as_ref());
    heads.any(|head| head.readable().is_ok() && !head.format.await_migration())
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

pub(crate) fn failed(error: impl std::fmt::Display) -> ReactorError {
    ReactorError::Upgrade {
        reason: error.to_string(),
    }
}

/// How often a move begins again over what another writer published while it
/// ran.
const ATTEMPTS: usize = 4;

/// Move `branch`, if it has to be, with the libraries read from `libraries`.
/// Nothing is pulled and nothing sent: see [`catch_up`] and
/// [`relocate_and_send`].
pub(crate) fn relocate<'a, Env: MoveProvider>(
    branch: &'a Branch,
    libraries: &'a dyn Libraries,
    env: &'a Env,
) -> Moving<'a> {
    Box::pin(run(branch, libraries, None, env))
}

/// [`relocate`] for a branch with an upstream, which has to take the move
/// before the branch has it: of the devices that share a space one moves it,
/// and the others take that. Where the upstream went on since the pull it is
/// refused, and nothing is written here ([`is_overtaken`]). `sending` is called
/// when it is converted and about to be sent.
pub(crate) fn relocate_and_send<'a, Env: MoveProvider>(
    branch: &'a Branch,
    libraries: &'a dyn Libraries,
    sending: &'a (dyn Fn() + Sync),
    env: &'a Env,
) -> Moving<'a> {
    Box::pin(run(branch, libraries, Some(sending), env))
}

/// How often a move that has to be sent begins again with a pull, where
/// another device was first.
pub(crate) const ROUNDS: usize = 4;

/// Whether a move was refused as its upstream went on since the pull.
pub(crate) fn is_overtaken(error: &ReactorError) -> bool {
    matches!(error, ReactorError::Push(PushError::NonFastForward { .. }))
}

/// What a move that failed for good means for `branch`: one the server did not
/// take waits, as a pull before it does.
pub(crate) fn unsent(branch: &Branch, error: ReactorError) -> ReactorError {
    if !matches!(error, ReactorError::Push(_) | ReactorError::Pull(_)) {
        return error;
    }
    waits(branch, error)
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

/// Whether a pull failed with `error` for the branch's head moved in its store
/// since the branch read it. Once refreshed, the branch can pull.
pub(crate) fn is_moved_here(error: &ReactorError) -> bool {
    matches!(
        error,
        ReactorError::Pull(PullError::Publish(PublishError::VersionMismatch { .. }))
    )
}

/// Whether a move ended because the head it began from was moved, by another
/// tab or a sync. One that is sent says so of its commit too.
fn moved_meanwhile(error: &MigrationError) -> bool {
    let (MigrationError::Commit(error) | MigrationError::Sync(SyncError::Commit(error))) = error
    else {
        return false;
    };
    matches!(
        error,
        CommitError::Publish(PublishError::VersionMismatch { .. })
    )
}

async fn run<Env: MoveProvider>(
    branch: &Branch,
    libraries: &dyn Libraries,
    send: Option<&(dyn Fn() + Sync)>,
    env: &Env,
) -> Result<Option<Report>, ReactorError> {
    before::may_leave(branch.name())?;
    for attempt in 1.. {
        if !is_due(branch, env).await? {
            return Ok(None);
        }
        may_move(branch, libraries, env).await?;
        before::keep(branch, send.is_some(), libraries, env).await?;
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
        let moved = match send {
            Some(sending) => {
                let moved = migrate_and_push(branch, &replacing, &analyzer, sending, env);
                Box::pin(moved).await
            }
            None => Box::pin(migrate(branch, &replacing, &analyzer, env)).await,
        };
        match moved {
            Ok(report) => return Ok(report),
            // Another tab, or a sync, moved the head: what it published is
            // asked again.
            Err(error) if attempt < ATTEMPTS && moved_meanwhile(&error) => {
                branch.refresh(env).await.map_err(failed)?;
            }
            Err(MigrationError::Commit(error) | MigrationError::Sync(SyncError::Commit(error))) => {
                return Err(error.into());
            }
            Err(MigrationError::Sync(SyncError::Push(error))) => return Err(error.into()),
            Err(MigrationError::Sync(SyncError::Pull(error))) => return Err(error.into()),
            Err(error) => return Err(failed(error)),
        }
    }
    unreachable!("the last attempt returns")
}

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
        let blank = installs::standing(branch, &[installs::HOME], env).await;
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
        let mut record = installs::record(seed, source, prior, installs::made(source), version);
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
        let the: Relation = "db.name/referent".parse().map_err(failed)?;
        let of: Entity = default.of.parse().map_err(failed)?;
        let set = found(branch, Selector::new().the(the).of(of), env).await?;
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

/// A name a library gives as a command, on a line of its own:
/// `(assert (ENTITY :seed/name! {:entity ENTITY}))`.
#[derive(Debug, PartialEq)]
struct Shipped<'a> {
    of: &'a str,
    entity: &'a str,
}

impl<'a> Shipped<'a> {
    /// The name `line` gives, if it gives one. A command of a library's that
    /// is another, or written otherwise, is refused, not passed over: what it
    /// says would be missing from every space that moves.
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
        let entity = said.strip_prefix(":seed/name! {:entity ");
        let entity = entity.and_then(|said| said.strip_suffix("}))"));
        let name = entity.map(|entity| Self { of, entity });
        name.map(Some).ok_or_else(|| {
            failed(format!(
                "a command in the library is not one a move can state: {form}"
            ))
        })
    }

    fn fact(&self) -> String {
        let Self { of, entity } = self;
        format!("(assert ({of} :name/referent {entity}))\n")
    }
}

/// How long the server may take to say where it stands before a branch that has
/// to be moved is said to wait for it. Long enough for a slow connection: what
/// the server has is fetched after that, without a limit.
const SERVER_WAIT: Duration = Duration::from_secs(20);

/// Ask the upstream of `branch` where it stands, ahead of a pull. Whether the
/// pull can take that answer
/// ([`Pull::assuming_upstream`](crate::pull::Pull::assuming_upstream)) and
/// need not ask again.
///
/// It is the first thing a pull asks, asked by itself so that it can be given
/// up: a server may take the connection and never answer, and what waits for
/// the move would never be told why.
///
/// A head that no release can use is no answer, and no reason to wait: any
/// peer can put one there, and the pull sets it aside.
pub(crate) async fn ask_upstream<Env: MoveProvider>(
    branch: &Branch,
    env: &Env,
) -> Result<bool, ReactorError> {
    let asked = pin!(branch.fetch().perform(env));
    let limit = pin!(sleep(SERVER_WAIT));
    match select(asked, limit).await {
        Either::Left((Ok(_), _)) => Ok(true),
        Either::Left((
            Err(FetchError::FetchRemoteBranch(FetchRemoteBranchError::Fact(error))),
            _,
        )) if Newer::of(&error).is_none() => Ok(false),
        Either::Left((Err(error), _)) => Err(PullError::from(error).into()),
        Either::Right(_) => Err(ReactorError::Waits {
            refused: false,
            reason: "its server does not answer".to_owned(),
        }),
    }
}

/// Bring `branch` up to where its upstream stands, before it moves, and send
/// nothing. Whether the move that follows is to be sent
/// ([`relocate_and_send`]). A rule another device deleted, or an edit it made, is then here
/// and not brought back or written over by a move made without it.
///
/// A branch with no upstream has nobody to agree with. Nor has one whose
/// account's email was never confirmed: its server never took anything of it,
/// and it is confirmed from inside tonk. Everything else is waited for
/// ([`ReactorError::Waits`]): a server that doesn't answer, and one that lets
/// this device do nothing, since access may come back. Waiting is not
/// enough where a later release moved the space there: that takes an update
/// ([`ReactorError::NewerFormat`]).
pub(crate) async fn catch_up<Env: MoveProvider>(
    branch: &Branch,
    download: Download,
    libraries: &dyn Libraries,
    env: &Env,
) -> Result<bool, ReactorError> {
    if tonk_account::peer::upstream(branch).is_none() {
        return Ok(false);
    }
    let pulled = async {
        let mut pull = branch.pull(download);
        if ask_upstream(branch, env).await? {
            pull = pull.assuming_upstream();
        }
        before::keep(branch, false, libraries, env).await?;
        pull.prepare(env).await?.commit(env).await?;
        Ok(())
    };
    match pulled.await {
        Ok(()) => Ok(true),
        Err(error) if serves_nothing_yet(&error) => Ok(false),
        Err(error) => Err(waits(branch, error)),
    }
}

/// Whether a pull failed with `error` as its account has yet to be confirmed.
/// The server then holds no other device's move, and the branch moves by
/// itself: the account has to open to be confirmed.
///
/// A device can still hold a move from before its account was deleted and
/// enrolled anew. The two are joined when they meet, as any two moves are.
pub(crate) fn serves_nothing_yet(error: &ReactorError) -> bool {
    crate::refusal::authorization_reason(error).is_some_and(awaits_activation)
}

/// What a move means for `branch` whose pull or push failed with `error`: it
/// waits, also where this device's access was revoked. Moved alone it could
/// not be joined with what the others moved once there is access again. What
/// is there is read from a line of its own meanwhile.
///
/// One failure is none to wait for: see [`serves_nothing_yet`].
pub(crate) fn waits(branch: &Branch, error: ReactorError) -> ReactorError {
    if let Some(newer) = Newer::of(&error) {
        return newer.error(branch);
    }
    if matches!(error, ReactorError::Waits { .. }) {
        return error;
    }
    ReactorError::Waits {
        refused: crate::refusal::authorization_reason(&error).is_some(),
        reason: error.to_string(),
    }
}

/// What a move of `branch` that failed with `error` is answered with: it waits
/// for its server where that could not be asked for something only it has.
/// Any other failure stays what it is.
pub(crate) fn unreached(branch: &Branch, error: ReactorError) -> ReactorError {
    let unavailable = matches!(
        crate::refusal::rejection_reason(&error),
        Some(Rejection::Unavailable { .. })
    );
    if unavailable && tonk_account::peer::upstream(branch).is_some() {
        return waits(branch, error);
    }
    error
}

/// Whether this device's person paused `branch`. The preference is a fact of
/// theirs on it, which an earlier release wrote as this one does.
pub(crate) async fn is_paused<Env: MoveProvider>(
    branch: &Branch,
    peer: &Did,
    env: &Env,
) -> Result<bool, ReactorError> {
    let replica = tonk_schema::Replica::new(peer.clone(), branch.of().clone());
    let enabled = Selector::new()
        .the(
            "xyz.tonk.sync/enabled"
                .parse::<Relation>()
                .expect("a relation"),
        )
        .of(replica.this().clone());
    let enabled = branch.claims().select(enabled).to_owned();
    let mut enabled = Box::pin(
        enabled
            .perform(env)
            .await
            .map_err(|error| CommitError::Fact(error.into()))?,
    );
    while let Some(fact) = enabled.next().await {
        if fact.map_err(CommitError::Fact)?.is == Value::Boolean(false) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What the name of a branch to read from begins with.
const ASIDE: &str = "tonk-reading-";

/// The branch that shows what a space holds at `revision`, or at two joined,
/// while the space can't be moved. Each head has one of its own, so that none is ever written
/// again, and another run of tonk finds the one it made.
pub(crate) fn aside(revision: &impl Debug) -> String {
    let revision = blake3::hash(format!("{revision:?}").as_bytes()).to_hex();
    format!("{ASIDE}{}", &revision[..16])
}

/// Whether the branch `name` is one to read from only.
pub(crate) fn is_aside(name: &str) -> bool {
    name.strip_prefix(ASIDE)
        .is_some_and(|hash| hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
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
