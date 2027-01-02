//! Command registration and the providers' run after a commit.
//!
//! [`command_providers`] builds the worker's command vocabulary, carried
//! on [`TonkState`]: one [`Registration`] per command, each naming the
//! surface it runs on ([`Surface`]). The vocabulary is registered on a
//! branch's dialog stack as that stack's providers
//! ([`CommandProviders::provide`], once per branch, through
//! [`BranchState::provide_once`]), and [`run_commands`] performs the
//! effect a dispatch landed: dialog runs every provider whose concept
//! each command's rows satisfy and writes its lifecycle rows, and the
//! worker drains the polls the request scheduled after.
//!
//! A command is a claim of a transient concept. A transaction through
//! the reactor writes it `.at(channel_layer())`, so dialog takes it as
//! the dispatch's stimulus (the branch's rules read it for one tick) and,
//! once the dispatch has published, lands it in the stack's `channel:`
//! layer for one instant, which the dispatch's report names
//! ([`Landed::effect`](crate::reactor::Landed::effect)). Nothing of a
//! command is stored or replicated.
//!
//! A command is a [`dialog_capability::Command`] run by a
//! [`Provider<C>`](dialog_capability::Provider) — there is no handler
//! function. The provider is [`CommandEnv`], a cheap handle over
//! [`AppState`]; registering a command requires `CommandEnv: Provider<C>`,
//! so capability is a compile-time gate. A command is self-contained: its
//! `execute` does its own IO and commits its own outcomes through the env,
//! and answers dialog with no rows of its own.
//!
//! The stack provider for a command is built per branch
//! ([`Scope`]): one provider per registration, answering the relation the
//! command is sent on. Its handler captures the state and the
//! branch the stack is of, reads the tick the command landed in from
//! the command itself ([`Tick`]: the asking client, `control:
//! tonk.session/client client:<id>`, which the committing route stamps
//! beside the commands and dialog hands each command as
//! `Command::tick`), reads the command from its record ([`Sent`]) and runs
//! `Provider::execute`. A command sent for a
//! branch that has no stack yet (an absent repository, a branch nobody
//! has made) goes through the profile's stack with its origin in the
//! tick's rows ([`relay_commands`]).
//!
//! [`TonkState`]: crate::worker::TonkState
//! [`BranchState::provide_once`]: crate::reactor::BranchState::provide_once

use std::sync::Arc;

use dialog_capability::{Command, Provider};
use dialog_common::{ConditionalSend, ConditionalSync};
use dialog_corpus::{Cardinality, Changes, Entity, Fact, Update as _, Value};
use dialog_query::{AttributeDescriptor, ConceptDescriptor};
use dialog_repository::{
    CommitError, Effect, EffectReport, Failure, Provider as CommandProvider, Stack,
};
use tonk_common::log;
use tonk_schema::command::{FromAgents, Sent, commands};

use super::AppState;
use crate::reactor::{control, stamp};

/// The environment commands run against — a cheap handle (clone of
/// [`AppState`]) that implements
/// [`Provider<C>`](dialog_capability::Provider) for each command `C` the
/// worker supports. The stack provider hands a clone to the decoded
/// command; `execute` does the work, reaching the operator/reactor by
/// re-locking through the `AppState`.
///
/// Capability is structural: a command runs iff `CommandEnv: Provider<C>`
/// is implemented. Registering a command requires that bound, so an
/// unsupported command won't even register. (The runtime UCAN-style gate
/// — the operator actually *holding* the capability — layers on top of
/// this later.)
#[derive(Clone)]
pub struct CommandEnv {
    state: AppState,
    origin: CommandOrigin,
    task: Task,
}

/// The repository + branch a command was triggered in, and the client
/// that asked. The repository and branch are the stack's the command
/// landed on, unless the tick it landed in says otherwise
/// ([`control::repo`], [`control::branch`]: a command relayed through
/// the profile's stack for a branch that has no stack yet); the client
/// is the tick's [`control::client`] row, which the committing route
/// stamps beside the commands.
///
/// [`control::repo`]: crate::reactor::control::repo
/// [`control::branch`]: crate::reactor::control::branch
/// [`control::client`]: crate::reactor::control::client
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandOrigin {
    /// The repository name (its routing key).
    pub repo: String,
    /// The branch name.
    pub branch: String,
    /// The service-worker client the triggering request originated from,
    /// when known. A handler whose effect is a page capability (e.g.
    /// navigation) posts a message back to this exact client — the service
    /// worker has no `window`, and a transient command never lands in a
    /// branch a subscription could observe, so the originating client is
    /// the only channel back to the page that asked for the effect.
    pub client: Option<crate::router::ClientId>,
}

impl CommandOrigin {
    /// The origin of a command that landed on `stack`'s branch in
    /// `tick`: the branch the tick names, else the stack's own, and the
    /// tick's client.
    fn of_tick(stack: &Scope, tick: Option<Tick>) -> Self {
        let tick = tick.unwrap_or_default();
        let (repo, branch) = match (tick.repo, tick.branch) {
            (Some(repo), Some(branch)) => (repo, branch),
            _ => (stack.repo.clone(), stack.branch.clone()),
        };
        Self {
            repo,
            branch,
            client: tick.client,
        }
    }
}

/// What the `channel:` entity's rows say of one tick: who asked for its
/// commands, and which branch they were sent for when it is not the
/// stack's own. Read from the rows dialog hands each command of the
/// tick ([`Tick::of_rows`] over `Command::tick`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tick {
    /// The asking client, from `control: tonk.session/client client:<id>`.
    pub client: Option<crate::router::ClientId>,
    /// The repository the commands were sent for, from
    /// `control: tonk.session/repo`.
    pub repo: Option<String>,
    /// The branch the commands were sent for, from
    /// `control: tonk.session/branch`.
    pub branch: Option<String>,
}

impl Tick {
    /// The tick whose `channel:` entity's rows are `rows` (a command's
    /// `tick()`); `None` when the tick carries none.
    pub fn of_rows(rows: &[Fact]) -> Option<Self> {
        if rows.is_empty() {
            return None;
        }
        let text = |the: dialog_corpus::Relation| {
            rows.iter().find_map(|row| match &row.is {
                Value::String(text) if row.the == the => Some(text.clone()),
                _ => None,
            })
        };
        Some(Self {
            client: rows.iter().find_map(|row| match &row.is {
                Value::Entity(entity) if row.the == control::client() => {
                    control::client_id(entity).map(crate::router::ClientId)
                }
                _ => None,
            }),
            repo: text(control::repo()),
            branch: text(control::branch()),
        })
    }

    /// Write this tick's rows on the `channel:` entity into `changes`'
    /// `channel:` share, beside the commands written there.
    fn stamp(&self, changes: &mut Changes) {
        if let Some(client) = &self.client {
            client_row(changes, client);
        }
        if let Some(repo) = &self.repo {
            stamp(changes, control::repo(), Value::String(repo.clone()));
        }
        if let Some(branch) = &self.branch {
            stamp(changes, control::branch(), Value::String(branch.clone()));
        }
    }
}

/// Write the asking `client` as the tick's `control: tonk.session/client
/// client:<id>` row into `changes`' `channel:` share, beside the
/// commands written there. A client id that makes no URI is not
/// written.
pub(crate) fn client_row(changes: &mut Changes, client: &crate::router::ClientId) {
    match control::client_entity(&client.0) {
        Some(entity) => stamp(changes, control::client(), Value::Entity(entity)),
        None => log!(
            "commands: client id {:?} makes no entity; not stamped",
            client.0
        ),
    }
}

/// What a provider uses to say what its command is doing, for the
/// invoker that follows it (see [`tonk_schema::invocation`]).
///
/// A followed command's report is dialog's `dialog.command/progress` row
/// of the command's entity in `channel:`, naming a state entity, with
/// the state's words beside it in the stack's `session:` layer; a rule
/// copies the progress into the invocation. A command nobody stamped as
/// followed reports nothing, so asking costs nothing.
#[derive(Clone, Default)]
pub struct Task {
    followed: Option<(Entity, Scope)>,
}

impl Task {
    /// The task of `command`, landed on `scope`'s stack: followed when
    /// its invoker stamped it.
    fn of(command: &dialog_repository::Command, scope: &Scope) -> Self {
        let followed = tonk_schema::invocation::followed(command.rows())
            .then(|| (command.entity().clone(), scope.clone()));
        Self { followed }
    }

    /// The command entity this task reports on, when it is followed.
    pub fn entity(&self) -> Option<&Entity> {
        self.followed.as_ref().map(|(entity, _)| entity)
    }

    /// Say the command is in `state`, a state entity such as
    /// `status:creating-space`, whose words are `status`. Waits for the
    /// report to land; a report that cannot land is logged and dropped,
    /// since the command itself goes on either way.
    pub async fn status(&self, state: Entity, status: impl Into<String>) {
        let Some((entity, scope)) = &self.followed else {
            return;
        };
        let mut report = Changes::new();
        report.associate(
            dialog_repository::progress_attr(),
            entity.clone(),
            Value::Entity(state.clone()),
            Cardinality::One,
        );
        // Everything an invocation carries lands in `channel:` for one
        // tick; the library's rules keep the state and its words.
        report.associate(
            tonk_schema::invocation::Reported::the().into(),
            state,
            Value::String(status.into()),
            Cardinality::One,
        );
        let origin = CommandOrigin {
            repo: scope.repo.clone(),
            branch: scope.branch.clone(),
            client: None,
        };
        let tonk = scope.state.read().await;
        let landed = match stack_of(&tonk.reactor, &origin)
            .acquire(&tonk.operator)
            .await
        {
            Ok(session) => session
                .state
                .stack()
                .invoke(report)
                .perform(&tonk.operator)
                .await
                .map(|_| ())
                .map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = landed {
            log!("commands: progress of {entity} not reported: {error}");
        }
    }
}

/// What a provider's [`Outcome`](tonk_schema::invocation::Outcome) answers
/// dialog with for the command at `entity`: for a success of a followed
/// command, its output as the invocation's `output` row in the stack's
/// `session:` layer; otherwise nothing. A failure is dialog's
/// [`Failure`], which dialog writes as the command's
/// `dialog.command/failed` row.
pub(crate) fn answer(
    entity: &Entity,
    followed: bool,
    outcome: tonk_schema::invocation::Outcome,
) -> Result<Changes, Failure> {
    let done = outcome.map_err(|failure| Failure::new(failure.0))?;
    let mut rows = Changes::new();
    if let (true, Some(output)) = (followed, done.output) {
        rows.associate_in(
            dialog_repository::session_layer(),
            tonk_schema::invocation::Output::the().into(),
            entity.clone(),
            Value::Entity(output),
            Cardinality::One,
        );
    }
    Ok(rows)
}

impl CommandEnv {
    /// Build the env over a clone of the shared state, scoped to the
    /// `origin` the triggering commit happened in.
    pub fn new(state: AppState, origin: CommandOrigin) -> Self {
        Self {
            state,
            origin,
            task: Task::default(),
        }
    }

    /// The same env, reporting progress through `task`: what a stack
    /// provider hands the command it runs.
    pub fn with_task(mut self, task: Task) -> Self {
        self.task = task;
        self
    }

    /// How a provider says what its command is doing, for whoever follows
    /// it. Does nothing for a command nobody follows, so a provider can
    /// always report.
    pub fn task(&self) -> &Task {
        &self.task
    }

    /// Borrow the underlying state — `Provider` impls re-lock through
    /// this to reach the operator and reactor.
    pub fn state(&self) -> &AppState {
        &self.state
    }

    /// The repository + branch this command was triggered in. A handler
    /// that operates on "the repo I fired in" (e.g. minting an invite
    /// for it) reads the origin repo name here and loads the repository
    /// through `state()`, rather than receiving the subject as a command
    /// field.
    pub fn origin(&self) -> &CommandOrigin {
        &self.origin
    }

    /// The service-worker client the triggering request came from, when
    /// known. A handler posts a page-capability effect (e.g. navigation)
    /// back to this client.
    pub fn client(&self) -> Option<&crate::router::ClientId> {
        self.origin.client.as_ref()
    }

    /// Whether the triggering commit landed on the profile branch — the
    /// Hub/FAB evaluation surface. `transact_profile` never names a
    /// repo, so an empty origin repo IS the profile; a non-empty one is
    /// a content branch, whose facts were matched by shape, not by who
    /// asked.
    pub fn from_profile(&self) -> bool {
        self.origin.repo.is_empty()
    }

    /// Whether a command fired here may act on the space at
    /// `target_key`.
    ///
    /// The rule that scopes every space-targeting command: a space may
    /// act on ITSELF (origin == target), and the PROFILE branch may act
    /// on any space by DID — it is the surface the Hub and FAB dispatch
    /// from. A content branch naming a DIFFERENT space is refused: a
    /// same-shaped fact committed on any joined space's branch (its own
    /// notation, or a same-origin POST to its `/transact`) must not
    /// reach into other spaces. This is a dispatch-level containment
    /// boundary, like Level-0 path routing — it has to live here
    /// because the operator itself holds time-bounded
    /// `Subject::any()` authority (see `session.rs`) and so cannot
    /// distinguish targets.
    pub fn may_target_space(&self, target_key: &str) -> bool {
        self.from_profile() || self.origin.repo == target_key
    }
}

/// Where a command runs: the profile branch — the Hub/FAB evaluation
/// surface, the one the user actually drives — a space (content)
/// branch, or either.
///
/// This is the vocabulary-level expression of the containment rule
/// [`CommandEnv::may_target_space`] enforces per provider: WHERE a
/// transient committed decides WHAT it can mean. The profile carries
/// the full vocabulary. A space branch carries only the commands that
/// are genuinely that space's to run; everything else (space lifecycle,
/// joins, account/passkey ceremonies, member promotion) simply does not
/// exist there, so a same-shaped fact committed on a joined space's
/// branch is refused instead of relying on each provider to notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    /// The profile branch alone.
    Profile,
    /// A space branch alone: what the profile has none of.
    Space,
    /// Either: a space acting on itself, dispatchable from the profile
    /// too — the FAB is routeless.
    Both,
}

impl Surface {
    /// Whether a command of this surface may run from `origin`.
    pub fn admits(self, origin: &CommandOrigin) -> bool {
        match self {
            Surface::Profile => origin.repo.is_empty(),
            Surface::Space => !origin.repo.is_empty(),
            Surface::Both => true,
        }
    }
}

/// What a stack's providers are built for: the state they re-lock
/// through, and the branch the stack is of — the origin of every
/// command that lands on it, unless the command's rows say otherwise.
#[derive(Clone)]
pub struct Scope {
    /// The shared state the providers' commands run against.
    pub state: AppState,
    /// The repository the stack's branch is of; empty for the profile.
    pub repo: String,
    /// The stack's branch.
    pub branch: String,
}

/// What a provider answers dialog with, boxed so every registration's
/// run has one type.
#[cfg(not(target_arch = "wasm32"))]
type Answer = futures_util::future::BoxFuture<'static, Result<Changes, Failure>>;
/// What a provider answers dialog with, boxed so every registration's
/// run has one type.
#[cfg(target_arch = "wasm32")]
type Answer = futures_util::future::LocalBoxFuture<'static, Result<Changes, Failure>>;

/// A decoded command, ready to run against the [`CommandEnv`] of its
/// tick.
#[cfg(not(target_arch = "wasm32"))]
type Run = Box<dyn FnOnce(CommandEnv) -> Answer + Send>;
/// A decoded command, ready to run against the [`CommandEnv`] of its
/// tick.
#[cfg(target_arch = "wasm32")]
type Run = Box<dyn FnOnce(CommandEnv) -> Answer>;

/// Reads a landed command as one registration's command, or says why it is
/// none.
#[cfg(not(target_arch = "wasm32"))]
type Decoding = Arc<dyn Fn(&dialog_repository::Command) -> Result<Run, String> + Send + Sync>;
/// Reads a landed command as one registration's command, or says why it is
/// none.
#[cfg(target_arch = "wasm32")]
type Decoding = Arc<dyn Fn(&dialog_repository::Command) -> Result<Run, String>>;

/// One command the worker provides: the relation its record is sent on, the
/// surface it runs on, and how a landed command is read as it.
pub struct Registration {
    surface: Surface,
    relation: &'static str,
    /// Whether an agent's needs the person's yes.
    asks: bool,
    decode: Decoding,
}

impl Registration {
    /// Where the command runs.
    pub fn surface(&self) -> Surface {
        self.surface
    }

    /// The relation its record is sent on.
    pub fn relation(&self) -> &'static str {
        self.relation
    }

    /// Whether this registration's stack provider claims the command whose
    /// rows are `rows`, as dialog has it
    /// ([`dialog_repository::Provider::claims`]).
    pub fn claims(&self, rows: &[Fact]) -> bool {
        let nothing = |_| async { Ok::<Changes, Failure>(Changes::new()) };
        CommandProvider::new(&record_on(self.relation), nothing).claims(rows)
    }

    /// Whether the command may run from `origin`.
    pub fn admits(&self, origin: &CommandOrigin) -> bool {
        self.surface.admits(origin)
    }
}

/// The concept of whatever is sent on `relation`: a provider claims all of it,
/// so that a record which isn't the command's is answered with what is wrong
/// with it rather than with nobody's having taken it.
fn record_on(relation: &str) -> ConceptDescriptor {
    let relation = relation.parse().expect("a command's relation parses");
    let record = AttributeDescriptor::new(relation, "", Cardinality::Many, None);
    ConceptDescriptor::try_from([("record", record)]).expect("one field makes a concept")
}

/// The refusal of the command on `relation` from `env`'s origin, whose surface
/// it is not of.
fn refusal(relation: &str, env: &CommandEnv) -> Failure {
    Failure::new(format!(
        "{relation} is no command of {}",
        if env.from_profile() {
            "the profile".to_owned()
        } else {
            format!("space '{}'", env.origin().repo)
        }
    ))
}

/// Run `command`, sent on `relation`: from the origin its tick names, refused
/// when the surface does not admit it from there, else read through `decode`
/// and run against the env of that origin. A command a hosted agent asks for
/// runs where the person `confirmed` it, once.
async fn dispatch(
    scope: Scope,
    surface: Surface,
    relation: &'static str,
    confirmed: Option<Confirmed>,
    decode: Decoding,
    command: dialog_repository::Command,
) -> Result<Changes, Failure> {
    let origin = CommandOrigin::of_tick(&scope, Tick::of_rows(command.tick()));
    let env = CommandEnv::new(scope.state.clone(), origin).with_task(Task::of(&command, &scope));
    if !surface.admits(env.origin()) {
        return Err(refusal(relation, &env));
    }
    if confirmed.is_some_and(|confirmed| !confirmed.take(relation, command.entity())) {
        return Err(Failure::new(
            "the person says yes to this command first, and wasn't asked: a rule sent it, not the \
             document they saw",
        ));
    }
    decode(&command).map_err(Failure::new)?(env).await
}

/// On a request, that the person said yes to the document it carries, and with
/// it to the commands the document sends. Only the hosted writer puts it there.
#[derive(Debug, Clone, Copy)]
pub struct SaidYes;

/// The commands the person said yes to that have not run yet, each by its
/// relation and entity. A document names them before it commits; a command a
/// rule derives is on no such list, however it came to be.
#[derive(Clone, Default)]
struct Confirmed(Arc<std::sync::Mutex<Vec<(String, Entity)>>>);

impl Confirmed {
    fn put(&self, this: &Entity, relation: &str) {
        let mut confirmed = self.0.lock().expect("no holder of this lock panics");
        confirmed.push((relation.to_string(), this.clone()));
    }

    fn take(&self, relation: &str, this: &Entity) -> bool {
        let mut confirmed = self.0.lock().expect("no holder of this lock panics");
        let held = confirmed.len();
        confirmed.retain(|(known, of)| known != relation || of != this);
        confirmed.len() < held
    }
}

/// The worker's command vocabulary: every command it provides, each with
/// the surface it runs on. Registered on each branch's stack as its
/// providers ([`provide`](Self::provide)).
#[derive(Default)]
pub struct CommandProviders {
    registrations: Arc<Vec<Registration>>,
    /// Of a hosted agent's vocabulary: what the person said yes to.
    confirmed: Option<Confirmed>,
}

impl CommandProviders {
    /// An empty vocabulary. Production uses [`command_providers`]; tests
    /// use this to install doubles.
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty vocabulary for the documents of a hosted agent: a command that
    /// [asks](FromAgents::Asks) runs only once the person said yes to it.
    pub fn for_agents() -> Self {
        Self {
            confirmed: Some(Confirmed::default()),
            ..Self::default()
        }
    }

    /// Whether a document may not send `this` on the relation `sent`: a hosted
    /// agent's, of a command the person says yes to first and hasn't. With
    /// `yes`, theirs is noted, so that the command runs.
    pub fn withholds(&self, this: &Entity, sent: &str, yes: bool) -> bool {
        let Some(confirmed) = &self.confirmed else {
            return false;
        };
        let mut asking = commands().into_iter();
        if !asking.any(|entry| entry.agents == FromAgents::Asks && entry.relation == sent) {
            return false;
        }
        if yes {
            confirmed.put(this, sent);
        }
        !yes
    }

    /// Register the command type `C`, run on `surface`. The behaviour is the
    /// [`Provider<C>`](dialog_capability::Provider) impl on [`CommandEnv`],
    /// so registration is just the type, and a command can only be registered
    /// if the env has the capability to run it. Chainable.
    pub fn command<C>(self, surface: Surface) -> Self
    where
        C: Sent
            + Command<Input = C, Output = tonk_schema::invocation::Outcome>
            + ConditionalSend
            + ConditionalSync
            + 'static,
        CommandEnv: Provider<C>,
    {
        self.push::<C, _>(surface, |command, rows| {
            let entity = rows.entity().clone();
            let followed = tonk_schema::invocation::followed(rows.rows());
            // The command is owned: the provider's `execute` re-locks
            // through the env, so nothing here holds a lock.
            Box::new(move |env: CommandEnv| -> Answer {
                Box::pin(async move { answer(&entity, followed, env.execute(command).await) })
            })
        })
    }

    /// Register a command answered by `answer` itself, whose result is the
    /// rows dialog writes as the answer, each in the layer it names. The other
    /// commands answer with nothing and commit through the env; this is for a
    /// command whose answer is the point (`intent-suggest`, answered in the
    /// stack's `session:` layer). Chainable.
    pub fn answering<C, F, Fut>(self, surface: Surface, answer: F) -> Self
    where
        C: Sent + ConditionalSend + ConditionalSync + 'static,
        F: Fn(CommandEnv, C) -> Fut + Clone + ConditionalSend + ConditionalSync + 'static,
        Fut: std::future::Future<Output = Result<Changes, Failure>> + ConditionalSend + 'static,
    {
        self.push::<C, _>(surface, move |command, _| {
            let answer = answer.clone();
            Box::new(move |env: CommandEnv| -> Answer { Box::pin(answer(env, command)) })
        })
    }

    /// Register `C`, run as `run` has it, after every one registered so far.
    fn push<C, F>(mut self, surface: Surface, run: F) -> Self
    where
        C: Sent,
        F: Fn(C, &dialog_repository::Command) -> Run + ConditionalSend + ConditionalSync + 'static,
    {
        let decode: Decoding = Arc::new(move |command: &dialog_repository::Command| {
            Ok(run(C::landed(command.rows())?, command))
        });
        let agents = C::entry().agents;
        assert!(
            self.confirmed.is_none() || agents != FromAgents::Never,
            "an agent has no `{}`",
            C::name()
        );
        Arc::get_mut(&mut self.registrations)
            .expect("the vocabulary is built before it is provided")
            .push(Registration {
                surface,
                relation: C::RELATION,
                asks: agents == FromAgents::Asks,
                decode,
            });
        self
    }

    /// Every command registered, in registration order — the order
    /// dialog tries their providers in.
    pub fn registrations(&self) -> &[Registration] {
        &self.registrations
    }

    /// `true` when nothing is registered.
    pub fn is_empty(&self) -> bool {
        self.registrations.is_empty()
    }

    /// Register every command's providers on `stack`, built for the
    /// branch at `repo` / `branch` over `state`: one stack provider per
    /// registration, running the command as [`dispatch`] does. Done once per branch, through
    /// [`BranchState::provide_once`](crate::reactor::BranchState::provide_once).
    pub fn provide(
        &self,
        stack: &Stack,
        state: AppState,
        repo: String,
        branch: String,
    ) -> Result<(), CommitError> {
        let scope = Scope {
            state,
            repo,
            branch,
        };
        for registration in self.registrations.iter() {
            let (surface, relation) = (registration.surface, registration.relation);
            let (decode, scope) = (registration.decode.clone(), scope.clone());
            let confirmed = self.confirmed.clone().filter(|_| registration.asks);
            let run = move |command| {
                let (scope, decode, confirmed) = (scope.clone(), decode.clone(), confirmed.clone());
                dispatch(scope, surface, relation, confirmed, decode, command)
            };
            stack.provide(CommandProvider::new(&record_on(relation), run))?;
        }
        Ok(())
    }
}

/// Build the command vocabulary. Registration is just the type and the
/// surface — the behaviour is the `Provider<C>` impl on [`CommandEnv`].
///
/// The same vocabulary builds for EVERY target — the browser, the CLI,
/// a TUI, a test. A command whose effect needs a page (a passkey
/// ceremony, a redirect) still registers everywhere; its provider
/// refuses visibly on a host without one rather than silently not
/// existing there. Where a chain genuinely needs a browser API, the
/// `cfg` sits on that leaf (`delete_space_storage_for`,
/// `worker_origin`, the `navigate` client messaging), never on a
/// registration.
///
/// A space branch runs only what is genuinely its own: loading a site
/// ([`Load`](tonk_schema::command::Load), whose target IS the origin),
/// renaming itself
/// ([`RenameRepository`](tonk_schema::command::RenameRepository), which
/// names its space and is refused cross-space by `may_target_space`),
/// requesting an invite for itself (the space view's share surface
/// dispatches on the space branch and its refusal publishes there),
/// and — until membership moves fully profile-side —
/// [`ExpelMember`](tonk_schema::command::ExpelMember), whose target is
/// likewise the origin space, and installing a library component
/// ([`InstallComponent`](tonk_schema::command::InstallComponent)) into
/// the origin space, which the profile has none of.
pub fn command_providers() -> CommandProviders {
    use Surface::{Both, Profile, Space};
    CommandProviders::new()
        .command::<tonk_schema::command::CreateSpace>(Profile)
        .command::<tonk_schema::command::PrepareSpace>(Profile)
        // A space may request an invite FOR ITSELF: the space view's
        // blank-canvas share (and the seeded `:tonk/invite` descriptor)
        // dispatches on the space's own branch, and the refusal flow
        // ("sharing unavailable") publishes to that same branch's
        // overlay. `may_target_space` keeps it self-scoped — a space
        // cannot mint for another space. Profile-side is still the
        // destination once that surface moves.
        .command::<tonk_schema::command::Invite>(Both)
        .command::<tonk_schema::command::AgentHandoff>(Both)
        .command::<tonk_schema::command::NewAgentInvite>(Both)
        .command::<tonk_schema::command::EnableSync>(Profile)
        .command::<tonk_schema::command::Load>(Both)
        .command::<tonk_schema::command::PromoteMember>(Profile)
        .command::<tonk_schema::command::PublishSpace>(Profile)
        .command::<tonk_schema::command::UnpublishSpace>(Profile)
        .command::<tonk_schema::command::InviteAgent>(Profile)
        .command::<tonk_schema::command::GrantAgentAccess>(Profile)
        .command::<tonk_schema::command::InviteByEmail>(Profile)
        .command::<tonk_schema::command::EnrollCustomer>(Profile)
        .command::<tonk_schema::command::ResendActivation>(Profile)
        .command::<tonk_schema::command::DeleteAccount>(Profile)
        .command::<tonk_schema::command::PersonalInvite>(Profile)
        .command::<tonk_schema::command::SendEmailInvitation>(Profile)
        .command::<tonk_schema::command::ClaimEmailInvitation>(Profile)
        .command::<tonk_schema::command::AuthorizeDevice>(Profile)
        .command::<tonk_schema::command::SignInVia>(Profile)
        .command::<tonk_schema::command::FinishSignInVia>(Profile)
        .command::<tonk_schema::command::AddRecoveryPhrase>(Profile)
        .command::<tonk_schema::command::AddPasskey>(Profile)
        .command::<tonk_schema::command::ExpelMember>(Both)
        .command::<tonk_schema::command::RemoveSpace>(Profile)
        .command::<tonk_schema::command::Join>(Profile)
        .command::<tonk_schema::command::CheckEmail>(Profile)
        .command::<tonk_schema::command::RegisterAccount>(Profile)
        .command::<tonk_schema::command::PauseSync>(Profile)
        .command::<tonk_schema::command::ProfileRename>(Profile)
        .command::<tonk_schema::command::RenameRepository>(Both)
        // Replication and update checks are the Hub's to ask for: it is
        // the surface that lists spaces this device may not hold, and
        // `ForgetInvite` clears a row that lives on this branch anyway.
        .command::<tonk_schema::command::AddProfile>(Profile)
        .command::<tonk_schema::command::SwitchProfile>(Profile)
        .command::<tonk_schema::command::SignOut>(Profile)
        .command::<tonk_schema::command::Home>(Profile)
        // The bar's own acts: each records a request on the asking tab's
        // site, which that tab's bar performs (see `site_request`).
        .command::<tonk_schema::command::AddAccount>(Profile)
        .command::<tonk_schema::command::ShareLink>(Profile)
        .command::<tonk_schema::command::ViewMembers>(Profile)
        .command::<tonk_schema::command::ConnectAgent>(Profile)
        .command::<tonk_schema::command::ConnectSpace>(Profile)
        // Opens the introspection overlay; the same site-request shape,
        // answered by the overlay rather than the bar.
        .command::<tonk_schema::command::Inspect>(Profile)
        // What the page in a tab has selected, recorded on its site.
        .command::<tonk_schema::command::SiteSelect>(Both)
        // A branch a page asked for that its space does not have yet.
        .command::<tonk_schema::command::CreateBranch>(Profile)
        // What was typed in the command palette, interpreted.
        .command::<tonk_schema::command::Interpret>(Both)
        // What the line could mean: answered in the stack's own layer, on
        // each branch the page asks (the space's and the profile's).
        .answering::<tonk_schema::command::Suggest, _, _>(Both, super::suggest::respond)
        .command::<tonk_schema::command::ReplicateSpace>(Profile)
        .command::<tonk_schema::command::ForgetInvite>(Profile)
        // A space may ask whether ITS OWN seed is behind: the check
        // targets the origin, and `may_target_space` keeps it there.
        // Replication is deliberately absent from a space — it cannot
        // ask to be pulled onto a device that does not have it yet,
        // because the request would have to arrive on the branch it is
        // asking for.
        .command::<tonk_schema::command::CheckUpdate>(Both)
        // A space installs a library component into itself; the profile
        // has no components to install.
        .command::<tonk_schema::command::InstallComponent>(Space)
}

/// The commands a hosted agent's writes run: those an MCP tool exposes
/// (`tonk_rename_space`, `tonk_remove_member`), and installing a library
/// component, which only writes into the space. The agent writes through
/// `tonk_evaluate`, which stores facts and lets rules derive more; a
/// command with no tool is a fact nothing acts on there, however it was
/// written or derived, so no effect is reachable that was not reviewed as
/// its own tool. Sharing, joining, leaving and creating a space are the
/// hosted writer's own paths, not commands.
pub fn agent_command_providers() -> CommandProviders {
    CommandProviders::for_agents()
        .command::<tonk_schema::command::RenameRepository>(Surface::Both)
        // The revocation is minted under the agent's own chain, so it
        // succeeds only for a member the agent's delegation admitted; the
        // access service refuses any other.
        .command::<tonk_schema::command::ExpelMember>(Surface::Both)
        // Installing a shipped library component writes its schema and
        // views into the space and nothing beyond it: a write like any
        // other `tonk_evaluate` does.
        .command::<tonk_schema::command::InstallComponent>(Surface::Space)
}

/// How many answer dispatches one request's chain may run: a provider's
/// answer that lands commands of its own continues it, and nothing in
/// the worker's providers does, so the bound only catches a rule that
/// re-dispatches what it is premised on.
const EFFECT_CHAIN_LIMIT: usize = 16;

/// The branch whose stack `origin`'s commands land on: the profile's
/// own repository for an empty origin repo.
fn stack_of<'a>(
    reactor: &'a crate::Reactor,
    origin: &'a CommandOrigin,
) -> crate::reactor::BranchReference<'a> {
    if origin.repo.is_empty() {
        reactor.profile_repository().branch(&origin.branch)
    } else {
        reactor.repository(&origin.repo).branch(&origin.branch)
    }
}

/// Perform `effect`, the stack's providers over the commands a dispatch
/// landed on the branch at `origin`, then drain the polls the request
/// scheduled. With no effect (a dispatch that landed no command, or
/// wrote nothing), the polls are still drained.
///
/// Called by a mutation path (e.g. `/transact`) after it answered, with
/// `AppState` in hand. The vocabulary is registered on the branch's
/// stack first if this is the branch's first effect
/// ([`CommandProviders::provide`]). Dialog runs, for each command in
/// order, every provider whose concept its rows satisfy, then one answer dispatch
/// through the stack that writes each command's lifecycle row
/// (`dialog.command/answered`, `failed` or `unhandled`), and reports
/// whether that dispatch landed commands of its own, whose effect
/// continues the chain. A command is self-contained: it does its own IO
/// and commits through the [`CommandEnv`], so there's no outcome
/// buffer to commit here, and its answer to dialog is empty.
///
/// The providers run one after another, not concurrently: that is the
/// order dialog performs an effect in.
///
/// TODO(stm): commands have no transactional isolation. A command reads
/// durable state through the env, decides, and commits — but between the
/// read and the commit another commit may have changed what it read. The
/// goal is STM-like optimistic concurrency: track the observed
/// revision/read-set and commit-or-conflict, re-running on conflict.
pub async fn run_commands(state: &AppState, origin: CommandOrigin, effect: Option<Effect>) {
    let operator = {
        let tonk = state.read().await;
        if effect.as_ref().is_some_and(|effect| !effect.is_empty()) {
            match stack_of(&tonk.reactor, &origin)
                .acquire(&tonk.operator)
                .await
            {
                Ok(session) => {
                    if let Err(error) = session.state.provide_once(|stack| {
                        tonk.commands.provide(
                            stack,
                            state.clone(),
                            origin.repo.clone(),
                            origin.branch.clone(),
                        )?;
                        // dialog's own: whether the replica holds a node,
                        // and bringing one local, asked by command.
                        dialog_repository::holdings::provide(stack, tonk.operator.clone())
                    }) {
                        log!("commands: registering the providers on {origin:?} failed: {error}");
                    }
                }
                Err(error) => {
                    log!("commands: no branch at {origin:?} to provide on: {error}");
                }
            }
        }
        tonk.operator.clone()
    };

    // Nothing here holds the state lock: every provider re-locks through
    // its env.
    let mut effect = effect;
    let mut answered = false;
    for _ in 0..EFFECT_CHAIN_LIMIT {
        let Some(next) = effect.take().filter(|effect| !effect.is_empty()) else {
            break;
        };
        match next.perform(&operator).await {
            Ok(report) => {
                report_effect(&origin, &report);
                answered |= !report.answered().is_empty();
                if !report.remaining() {
                    break;
                }
                effect = Some(report.effect());
            }
            Err(error) => {
                log!("commands: the answer dispatch at {origin:?} failed: {error}");
                break;
            }
        }
    }

    // Drain every poll the request scheduled — the triggering commit plus
    // anything its providers committed or wrote to the overlay — in one
    // pass. This is the single point that turns scheduled writes into
    // subscription broadcasts; coalesced by branch identity. An answer a
    // provider gave lands through the effect's own dispatch, outside the
    // reactor's commit, in a layer the branch's subscriptions read
    // (`intent/suggest` answers in `session:`), so the branch is polled
    // for it too.
    let tonk = state.read().await;
    if answered
        && let Ok(session) = stack_of(&tonk.reactor, &origin)
            .acquire(&tonk.operator)
            .await
    {
        tonk.reactor
            .schedule_poll(std::sync::Arc::clone(&session.state));
    }
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;
}

/// Log what an effect did not do: a provider that failed, with its
/// reason, and a command no provider claims. The latter is the one
/// place a command whose rows satisfy no concept can be seen: the
/// command landed, so the page believes it asked.
fn report_effect(origin: &CommandOrigin, report: &EffectReport) {
    let surface = if origin.repo.is_empty() {
        "the profile".to_owned()
    } else {
        format!("space '{}'", origin.repo)
    };
    for (entity, reason) in report.failed() {
        log!("commands: {entity} on {surface}: {reason}");
    }
    for entity in report.unhandled() {
        log!("commands: no provider on {surface} claims {entity}");
    }
}

/// Send `commands`, sent for the branch at `origin` which has no stack —
/// an absent repository, a branch nobody has made yet — through the
/// profile's stack, their origin in the tick's rows, and perform their
/// effect there. A command for such a branch has nothing durable to
/// land beside and no library whose rules could read it, so the
/// profile's stack, which every worker holds, carries it to its
/// provider; the provider takes the origin from the tick
/// ([`CommandOrigin::of_tick`]), so it acts on the branch the command
/// was sent for.
///
/// The stack is the account's, or, while the account waits to be moved to this
/// release and its own can take nothing, that of the branch the profile keeps
/// for itself.
pub async fn relay_commands(state: &AppState, origin: CommandOrigin, commands: Changes) {
    let profile = {
        let tonk = state.read().await;
        let account = tonk.reactor.profile_repository();
        let account = account.branch(&tonk.active_branch);
        let waits = account.migration_pending(&tonk.operator).await;
        CommandOrigin {
            repo: String::new(),
            branch: match waits.unwrap_or(false) {
                true => super::repository::META_BRANCH.to_owned(),
                false => tonk.active_branch.clone(),
            },
            client: origin.client.clone(),
        }
    };
    let mut sent = Changes::new();
    Tick {
        client: origin.client.clone(),
        repo: Some(origin.repo.clone()),
        branch: Some(origin.branch.clone()),
    }
    .stamp(&mut sent);
    sent.merge(commands);
    match invoke_on(state, &profile, sent).await {
        Ok(effect) => run_commands(state, profile, Some(effect)).await,
        Err(error) => {
            log!("commands: relaying {origin:?}'s commands through the profile failed: {error}")
        }
    }
}

/// Invoke `commands` through the stack of the branch at `origin`,
/// under its transactor lock, and return the effect of what landed.
async fn invoke_on(
    state: &AppState,
    origin: &CommandOrigin,
    commands: Changes,
) -> Result<Effect, crate::TonkWorkerError> {
    let tonk = state.read().await;
    let session = stack_of(&tonk.reactor, origin)
        .acquire(&tonk.operator)
        .await
        .map_err(|error| crate::TonkWorkerError::NotFound(error.to_string()))?;
    let _transacting = session.transactor().lock().await;
    let report = session
        .state
        .stack()
        .invoke(commands)
        .perform(&tonk.operator)
        .await
        .map_err(|error| crate::TonkWorkerError::Internal(error.to_string()))?;
    Ok(report.effect())
}

/// Invoke `commands` as the branch at `origin` would land them — through
/// its stack when it has one, the client stamped on the tick, or relayed through the profile's when it has none — and
/// perform their effect: what a route does in two steps, for a test or
/// a caller holding the rows rather than a request.
#[cfg(test)]
pub(crate) async fn invoke_commands(state: &AppState, origin: CommandOrigin, commands: Changes) {
    let mut sent = Changes::new();
    if let Some(client) = &origin.client {
        client_row(&mut sent, client);
    }
    sent.merge(commands.clone());
    match invoke_on(state, &origin, sent).await {
        Ok(effect) => run_commands(state, origin, Some(effect)).await,
        Err(crate::TonkWorkerError::NotFound(_)) => relay_commands(state, origin, commands).await,
        Err(error) => log!("commands: invoking at {origin:?} failed: {error}"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use dialog_repository::holdings::{FETCH, PROBE};
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Mutex;

    use dialog_notation::phase::Claim;
    use dialog_notation::phase::claim::Type;
    use dialog_notation::{Syntax, parse};
    use serde_json::{Value as Json, json};
    use tonk_schema::command::{Declared, ExpelMember, ProfileRename, sent};
    use tonk_worker_api::Invocation;

    use super::*;

    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_service_worker);

    /// The rows that send `command`, as a page asks for it.
    pub(crate) fn sends(command: &str, record: Json) -> Changes {
        let Json::Object(record) = record else {
            panic!("a record")
        };
        sent(&Invocation {
            command: command.into(),
            record,
            this: "cmd:1".into(),
            followed_at: None,
        })
        .unwrap()
    }

    /// The names `:profile/rename` was sent with to [`listening`], and the
    /// client each came from.
    static HEARD: Mutex<Vec<(String, Option<String>)>> = Mutex::new(Vec::new());

    /// The tests that read what was heard take turns.
    pub(crate) async fn turn() -> tokio::sync::MutexGuard<'static, ()> {
        static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let turn = TURN.lock().await;
        heard();
        turn
    }

    /// Take what was heard.
    pub(crate) fn heard() -> Vec<(String, Option<String>)> {
        std::mem::take(&mut *HEARD.lock().unwrap())
    }

    /// The one command `:profile/rename`, which is heard and does nothing.
    pub(crate) fn listening(surface: Surface) -> CommandProviders {
        let hear = |env: CommandEnv, command: ProfileRename| async move {
            let client = env.client().map(|client| client.0.clone());
            HEARD.lock().unwrap().push((command.name, client));
            Ok(Changes::new())
        };
        CommandProviders::new().answering::<ProfileRename, _, _>(surface, hear)
    }

    /// What the whole library says of commands.
    #[derive(Default)]
    struct Library {
        /// Each concept declared under a name, and where.
        declares: Vec<(String, Claim)>,
        /// Each command sent, by a rule, a view or a script, and where.
        sends: BTreeMap<String, BTreeSet<&'static str>>,
        /// The commands a rule is premised on.
        reads: BTreeSet<String>,
    }

    impl Library {
        fn read() -> Self {
            let mut library = Self::default();
            for (path, text) in tonk_library::files() {
                for at in ["invoke(':", "invoke(\":"] {
                    for call in text.split(at).skip(1) {
                        let name = call.split(['\'', '"']).next().unwrap();
                        library.sent(name, path);
                    }
                }
                if !path.ends_with(".clj") {
                    continue;
                }
                for form in parse(text).unwrap_or_else(|error| panic!("{path}: {error}")) {
                    let bare = match &form {
                        Syntax::Said(form, _) => &**form,
                        form => form,
                    };
                    if let Ok(claim) = Claim::read(bare) {
                        library.declares.push((path.to_string(), claim));
                    }
                    library.walk(&form, path, false);
                }
            }
            library
        }

        fn sent(&mut self, name: &str, path: &'static str) {
            let sent = self.sends.entry(format!(":{name}"));
            sent.or_default().insert(path);
        }

        /// Note the commands in `form`, `premised` where a rule reads them.
        fn walk(&mut self, form: &Syntax, path: &'static str, premised: bool) {
            match form {
                Syntax::Constant(Value::String(_)) => {}
                Syntax::Constant(_) | Syntax::Reference(_) => {
                    let name = form.to_string();
                    let name = name
                        .strip_prefix(':')
                        .and_then(|name| name.strip_suffix('!'));
                    match name.filter(|name| name.contains('/')) {
                        Some(name) if premised => {
                            self.reads.insert(format!(":{name}"));
                        }
                        Some(name) => self.sent(name, path),
                        None => {}
                    }
                }
                Syntax::Application(head, to) => {
                    self.walk(head, path, premised);
                    // Of a `rule` every part is a premise but what it
                    // concludes and writes.
                    let of_rule = head.to_string() == "rule";
                    for item in &to.items {
                        let says = matches!(item, Syntax::Application(head, _)
                            if ["deduce", "assert", "retract"]
                                .contains(&head.to_string().as_str()));
                        self.walk(item, path, premised || of_rule && !says);
                    }
                    for (name, term) in &to.terms {
                        self.walk(term, path, premised || name == "when");
                    }
                }
                Syntax::Map(entries) => {
                    for (name, value) in entries {
                        self.walk(name, path, premised);
                        self.walk(value, path, premised || name.to_string() == ":when");
                    }
                }
                Syntax::Tuple(items) => {
                    items
                        .iter()
                        .for_each(|item| self.walk(item, path, premised));
                }
                Syntax::Said(form, _) => self.walk(form, path, premised),
                Syntax::Variable(_) | Syntax::Blank => {}
            }
        }
    }

    /// Every command the library sends has a handler, dialog's or the worker's,
    /// or a rule that answers it, and every handler's command is declared as the
    /// handler reads it. What a handler may go without, a document may leave out
    /// or ask for: a space's own invitation names no space, the profile's does.
    #[dialog_common::test]
    fn every_command_of_the_library_is_answered() {
        let library = Library::read();
        assert!(library.sends.len() > 30, "{:?}", library.sends);
        let providers = command_providers();
        let handled = |relation: &str| {
            let mut registrations = providers.registrations().iter();
            registrations.any(|registration| registration.relation() == relation)
        };
        let listed: BTreeMap<_, _> = commands()
            .into_iter()
            .map(|entry| (entry.name(), entry))
            .collect();

        let mut wrong = Vec::new();
        for (name, paths) in &library.sends {
            let answered = listed
                .get(name)
                .is_some_and(|entry| handled(entry.relation));
            let mut declared = library.declares.iter();
            let dialogs = declared.any(|(_, claim)| {
                format!(":{}", claim.name) == *name && [PROBE, FETCH].contains(&&*claim.the)
            });
            if !answered && !dialogs && !library.reads.contains(name) {
                wrong.push(format!(
                    "`{name}`, sent in {paths:?}, is answered by nothing"
                ));
            }
        }
        for (name, entry) in &listed {
            if !handled(entry.relation) {
                wrong.push(format!("`{name}` is on the list and has no handler"));
            }
            let mut declared = library.declares.iter();
            if !declared.any(|(_, claim)| claim.the == entry.relation) {
                wrong.push(format!("`{name}` has a handler and no declaration"));
            }
        }
        for (path, claim) in &library.declares {
            let name = format!(":{}", claim.name);
            let entry = commands()
                .into_iter()
                .find(|entry| entry.relation == claim.the);
            let (Some(entry), Type::Record(members)) = (entry, &claim.value) else {
                continue;
            };
            let said = |name: &str| members.iter().find(|(said, _)| *said == name);
            let read = |Declared {
                            name,
                            kind,
                            optional,
                        }: &Declared| match said(name) {
                Some((_, field)) => {
                    let form = field.kind.form().to_string();
                    form == *kind && (*optional || !field.optional)
                }
                None => *optional,
            };
            let known = |name: &str| entry.members.iter().any(|member| member.name == name);
            let fits =
                entry.members.iter().all(read) && members.iter().all(|(name, _)| known(name));
            if name != entry.name() || !fits {
                let read = &entry.members;
                wrong.push(format!(
                    "{path} has `{name}` hold {members:?}, its handler {read:?}"
                ));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// One relation has one handler: of two, dialog would run both.
    #[dialog_common::test]
    fn a_command_is_registered_once() {
        for providers in [command_providers(), agent_command_providers()] {
            let registered = providers.registrations().iter();
            let relations: BTreeSet<_> = registered.map(Registration::relation).collect();
            assert_eq!(relations.len(), providers.registrations().len());
        }
    }

    /// What the profile alone may send is refused from a space, whose facts
    /// anyone who writes there can put.
    #[dialog_common::test]
    fn a_space_origin_is_refused_the_profile_only_commands() {
        let providers = command_providers();
        let space = CommandOrigin {
            repo: "did:key:zSomeSpace".to_string(),
            branch: "main".to_string(),
            client: None,
        };
        let registered = providers.registrations().iter();
        let admitted: BTreeSet<_> = registered
            .filter(|registration| registration.admits(&space))
            .map(Registration::relation)
            .collect();
        let expected = [
            "xyz.tonk.library/install",
            "xyz.tonk.member/expel",
            "xyz.tonk/agent-handoff",
            "xyz.tonk/check-update",
            "xyz.tonk/intent-interpret",
            "xyz.tonk/intent-suggest",
            "xyz.tonk/invite",
            "xyz.tonk/load",
            "xyz.tonk/new-agent-invite",
            "xyz.tonk/rename-repository",
            "xyz.tonk/site-select",
        ];
        assert_eq!(admitted, BTreeSet::from(expected));
        let mut registered = providers.registrations().iter();
        let install = registered.find(|known| known.relation() == "xyz.tonk.library/install");
        assert!(!install.unwrap().admits(&CommandOrigin::default()));
    }

    /// The commands a hosted agent's documents run are the ones reviewed for
    /// it, and those that ask are never run by a rule's word.
    #[dialog_common::test]
    fn an_agent_runs_only_the_commands_reviewed_for_it() {
        let registered = agent_command_providers();
        let registered: BTreeSet<_> = registered
            .registrations()
            .iter()
            .map(|registration| (registration.relation(), registration.asks))
            .collect();
        let expected = [
            ("xyz.tonk.library/install", false),
            ("xyz.tonk.member/expel", true),
            ("xyz.tonk/rename-repository", true),
        ];
        assert_eq!(registered, BTreeSet::from(expected));

        let providers = agent_command_providers();
        let this: Entity = "cmd:1".parse().unwrap();
        let held = commands().into_iter().map(|entry| entry.relation);
        let held: BTreeSet<_> = held
            .filter(|relation| providers.withholds(&this, relation, false))
            .collect();
        let asking = [
            "xyz.tonk.member/expel",
            "xyz.tonk/invite",
            "xyz.tonk/rename-repository",
        ];
        assert_eq!(held, BTreeSet::from(asking));
    }

    #[cfg(not(target_arch = "wasm32"))]
    mod run {
        use super::*;
        use crate::router::AppState;

        async fn listening_state(surface: Surface) -> AppState {
            let state = native::test_state().await;
            state.write().await.shared_mut().commands = listening(surface);
            state
        }

        fn rename(name: &str) -> Changes {
            sends(":profile/rename", json!({ "name": name }))
        }

        /// A command reaches its handler with what it holds, and with the
        /// client that sent it alone: nothing is left of the last one's.
        #[dialog_common::test]
        async fn a_command_reaches_its_handler_with_the_client_that_sent_it() {
            let _turn = turn().await;
            let state = listening_state(Surface::Both).await;
            let tab = CommandOrigin {
                client: Some(crate::router::ClientId("tab-42".to_owned())),
                ..CommandOrigin::default()
            };
            invoke_commands(&state, tab, rename("Ada")).await;
            invoke_commands(&state, CommandOrigin::default(), rename("Grace")).await;
            let tab = Some("tab-42".to_string());
            assert_eq!(heard(), [("Ada".into(), tab), ("Grace".into(), None)]);
        }

        /// A record that isn't the command's is refused with what is wrong,
        /// and what no handler knows runs none.
        #[dialog_common::test]
        async fn only_the_commands_own_record_runs_it() {
            let _turn = turn().await;
            let state = listening_state(Surface::Both).await;
            let name = Value::String("name".into());
            let record = dialog_corpus::Composite::map([(name, Value::Boolean(true))]).unwrap();
            let mut changes = Changes::new();
            changes.associate_in(
                dialog_repository::channel_layer(),
                "xyz.tonk.profile/rename".parse().unwrap(),
                "cmd:1".parse().unwrap(),
                Value::Composite(record),
                Cardinality::Many,
            );
            invoke_commands(&state, CommandOrigin::default(), changes).await;
            let home = sends(":tonk/home", json!({ "time": 1.0 }));
            invoke_commands(&state, CommandOrigin::default(), home).await;
            assert_eq!(heard(), []);
        }

        #[dialog_common::test]
        async fn a_surface_refuses_a_command_from_the_wrong_origin() {
            let _turn = turn().await;
            let state = listening_state(Surface::Profile).await;
            let space = CommandOrigin {
                repo: "did:key:zSomeSpace".to_owned(),
                branch: "main".to_owned(),
                client: None,
            };
            invoke_commands(&state, space, rename("Ada")).await;
            assert_eq!(heard(), []);
        }

        /// A command a document sends is answered as one a page sends.
        #[dialog_common::test]
        async fn the_evaluate_route_answers_a_command() {
            use axum::body::Body;
            use axum::http::{Request, StatusCode};
            use tower::ServiceExt as _;

            let _turn = turn().await;
            let state = listening_state(Surface::Both).await;
            let branch = {
                let tonk = state.read().await;
                let branch = tonk
                    .reactor
                    .profile_repository()
                    .branch(&tonk.active_branch);
                let declared =
                    "(concept :profile/rename :the xyz.tonk.profile/rename :as {:name text})";
                crate::router::evaluate::write_on(&tonk, branch, declared.into()).await;
                tonk.active_branch.clone()
            };
            let (app, _lsp) = crate::api_router_from_state(state);
            let request = Request::builder()
                .uri(format!(
                    "/api/repository/profile:tonk/branch/{branch}/evaluate"
                ))
                .method("POST")
                .body(Body::from("(:profile/rename! {:name \"Ada\"})"))
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
            assert_eq!(status, StatusCode::OK, "{body:?}");
            assert_eq!(heard(), [("Ada".into(), None)]);
        }
    }

    /// The real vocabulary over real state, natively.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) mod native {
        use super::*;
        use crate::router::AppState;
        use crate::router::evaluate::{evaluate_body, evaluate_body_with_commands};
        use crate::worker::TonkState;
        use dialog_query::{Output as _, Query, Term};
        use tonk_schema::Replica;
        use tonk_schema::prelude::DidExt as _;

        /// A full native `TonkState` over default storage — the same
        /// construction `account_state`'s native tests use, minus the
        /// access service (nothing here needs an account). The registry
        /// installed is the REAL one, not a test double.
        pub(crate) async fn test_state() -> AppState {
            let name = format!("command-dispatch-test-{}", rand::random::<u64>());
            // Isolate the directory-level system key as well as the profile.
            let directory = dialog_effects::storage::Directory::At(
                std::env::temp_dir()
                    .join(&name)
                    .to_string_lossy()
                    .into_owned(),
            );
            let (storage, profile) = crate::device::open_profile_at(&name, directory.clone())
                .await
                .unwrap();
            let session = crate::session::open(&profile).await.unwrap();
            let reactor = crate::reactor_for(profile.credential().clone());
            let state = TonkState::from_parts(
                session.operator,
                session.expires_at,
                crate::router::repository::PROFILE_BRANCH.to_owned(),
                crate::worker::TonkShared {
                    profile,
                    storage,
                    profile_name: name.clone(),
                    reactor,
                    admission: Default::default(),
                    reject_admission_content_reads: Default::default(),
                    retiring: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    view_bindings: Default::default(),
                    bridges: Default::default(),
                    sync_queue: Default::default(),
                    commands: crate::router::command_providers(),
                    clients: Default::default(),
                    seed_upgrades: Default::default(),
                    account_keys: Default::default(),
                    profile_library: Default::default(),
                    registry: crate::device::Registry::new(name.clone(), directory),
                    profile_transition: Default::default(),
                    context_generation: Default::default(),
                    profile_swaps: Default::default(),
                    profile_hydration: Default::default(),
                },
            );
            crate::router::repository::bootstrap_profile(&state)
                .await
                .unwrap();
            std::sync::Arc::new(crate::StateLock::new(state))
        }

        /// The subject DIDs of every user-space replica the profile
        /// lists — the Hub's source of truth, read the same way
        /// `require_real_space` reads it.
        async fn space_subjects(state: &AppState) -> Vec<dialog_varsig::Did> {
            let tonk = state.read().await;
            let meta = tonk
                .reactor
                .profile_repository()
                .branch(&tonk.active_branch)
                .acquire(&tonk.operator)
                .await
                .unwrap();
            let rows: Vec<Replica> = meta
                .handle()
                .query()
                .select(Query::<Replica> {
                    this: Term::var("this"),
                    subject: Term::var("subject"),
                    profile: Term::var("profile"),
                    kind: Term::var("kind"),
                })
                .perform(&tonk.operator)
                .try_vec()
                .await
                .unwrap();
            rows.into_iter()
                .filter(|replica| replica.kind == Replica::repository_kind())
                .filter_map(|replica| replica.subject.0.to_string().parse().ok())
                .collect()
        }

        /// Serve `files` (path → body) over plain HTTP/1.1 on a loopback
        /// port, answering anything else 404, and return the base URL.
        fn serve(files: &'static [(&'static str, &'static str)]) -> String {
            use std::io::{BufRead as _, BufReader, Write as _};

            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut request = String::new();
                    let _ = reader.read_line(&mut request);
                    let path = request.split_whitespace().nth(1).unwrap_or("").to_owned();
                    // Drain the headers so the client sees a clean response.
                    let mut line = String::new();
                    while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                        line.clear();
                    }
                    let mut stream = stream;
                    let response = match files.iter().find(|(file, _)| *file == path) {
                        Some((_, body)) => format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        ),
                        None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_owned(),
                    };
                    let _ = stream.write_all(response.as_bytes());
                }
            });
            base
        }

        /// Send `command` from the profile, as the Hub does.
        async fn from_hub(state: &AppState, command: &str, record: Json) {
            invoke_commands(state, CommandOrigin::default(), sends(command, record)).await;
        }

        fn origin(repo: &str) -> CommandOrigin {
            CommandOrigin {
                repo: repo.to_owned(),
                branch: "main".into(),
                client: None,
            }
        }

        /// Preparing for a space makes none and saves nothing in the profile.
        /// One asked for meanwhile is made all the same.
        #[dialog_common::test]
        async fn it_prepares_for_a_space_and_writes_nothing() {
            async fn saved(state: &AppState) -> String {
                let tonk = state.read().await;
                let profile = tonk.reactor.profile_repository();
                let branch = profile.branch(&tonk.active_branch);
                let branch = branch.acquire(&tonk.operator).await.unwrap();
                format!("{:?}", branch.handle().revision())
            }
            let state = test_state().await;
            let before = saved(&state).await;
            let record = json!({ "at": 1 });
            let sent = sends(":space/prepare", record.clone());
            invoke_commands(&state, origin("did:key:zSomeSpace"), sent).await;
            from_hub(&state, ":space/prepare", record.clone()).await;
            assert_eq!(saved(&state).await, before);
            assert!(space_subjects(&state).await.is_empty());

            let prepare = from_hub(&state, ":space/prepare", record);
            let create = from_hub(&state, ":space/create", json!({ "name": "Garden" }));
            futures_util::join!(prepare, create);
            assert_eq!(space_subjects(&state).await.len(), 1);
            assert_ne!(saved(&state).await, before);
        }

        #[dialog_common::test]
        async fn it_makes_and_removes_a_space() {
            let state = test_state().await;
            assert!(space_subjects(&state).await.is_empty());
            from_hub(&state, ":space/create", json!({ "name": "Garden" })).await;
            let spaces = space_subjects(&state).await;
            assert_eq!(spaces.len(), 1);
            let remove = json!({ "subject": spaces[0].to_string() });

            // Another space cannot have it removed.
            let sent = sends(":space/remove", remove.clone());
            invoke_commands(&state, origin("did:key:zSomeOtherSpace"), sent).await;
            assert_eq!(space_subjects(&state).await, spaces);

            from_hub(&state, ":space/remove", remove).await;
            assert!(space_subjects(&state).await.is_empty());
        }

        #[dialog_common::test]
        async fn it_copies_a_space_for_the_profile_alone() {
            let state = test_state().await;
            from_hub(&state, ":space/create", json!({ "name": "Original" })).await;
            let original = space_subjects(&state).await[0].clone();
            let copy = json!({ "name": "Copy", "copy-from": original.to_string() });

            let sent = sends(":space/create", copy.clone());
            invoke_commands(&state, origin(original.repo_key()), sent).await;
            assert_eq!(space_subjects(&state).await.len(), 1);

            from_hub(&state, ":space/create", copy).await;
            let spaces = space_subjects(&state).await;
            assert_eq!(spaces.len(), 2);
            assert!(spaces.contains(&original));

            // A source that is none is a failed copy, never a blank space.
            let none = json!({ "name": "Copy", "copy-from": "did:key:zNobody" });
            from_hub(&state, ":space/create", none).await;
            assert_eq!(space_subjects(&state).await.len(), 2);
        }

        const SEED_FILES: &[(&str, &str)] = &[
            (
                "/lib/seed.clj",
                "(concept :seed/body :the xyz.test.seed/body :as text)\n\
                 (assert (id:seeded :seed/body \"@include ./body.txt\"))\n",
            ),
            ("/lib/body.txt", "hello from a seed\n"),
        ];

        /// SPACE-15: a space from a catalog's template has every file the
        /// catalog vouches for, or isn't made.
        #[dialog_common::test]
        async fn it_creates_from_a_remote_catalog_and_refuses_changed_sources() {
            const CATALOG: &str = include_str!("../../tests/fixtures/discover/catalog.json");
            const MODEL: &str = include_str!("../../tests/fixtures/discover/model.clj");
            const VIEW: &str = include_str!("../../tests/fixtures/discover/view.clj");
            for (view, expected) in [(VIEW, 1), ("changed after catalog publication", 0)] {
                let files = Box::leak(Box::new([
                    ("/catalog.json", CATALOG),
                    ("/model.clj", MODEL),
                    ("/view.clj", view),
                ]));
                let template = format!("{}/catalog.json#remote-demo", serve(files));
                let state = test_state().await;
                let record = json!({ "name": "Remote", "template": template });
                from_hub(&state, ":space/create", record).await;
                assert_eq!(space_subjects(&state).await.len(), expected);
            }
        }

        /// The document at the seed's address is written into the new space
        /// after the library, what it includes read beside it.
        #[dialog_common::test]
        async fn it_seeds_a_new_space_from_a_url() {
            let base = serve(SEED_FILES);
            let state = test_state().await;
            let record = json!({ "name": "Seeded", "seed": format!("{base}/lib/seed.clj") });
            from_hub(&state, ":space/create", record).await;
            let spaces = space_subjects(&state).await;
            assert_eq!(spaces.len(), 1);
            assert_eq!(
                read(
                    &state,
                    spaces[0].repo_key(),
                    "(select (id:seeded :seed/body ?body))"
                )
                .await,
                ["(id:seeded :seed/body \"hello from a seed\n\")"]
            );
        }

        #[dialog_common::test]
        async fn it_creates_nothing_when_the_seed_cannot_be_used() {
            let base = serve(SEED_FILES);
            let state = test_state().await;
            for seed in [
                &format!("{base}/lib/missing.clj"),
                "ftp://example.test/seed.clj",
                "not a url",
            ] {
                let record = json!({ "name": "Refused", "seed": seed });
                from_hub(&state, ":space/create", record).await;
                assert!(space_subjects(&state).await.is_empty(), "{seed}");
            }
        }

        /// What `query` answers in the space `repo`.
        async fn read(state: &AppState, repo: &str, query: &str) -> Vec<String> {
            let tonk = state.read().await;
            let answer = evaluate_body(&tonk, repo, "main", query.to_owned(), false);
            let answer = answer.await.unwrap();
            assert_eq!(answer.diagnostics, [], "{query}");
            let rows = answer
                .matches_after
                .into_iter()
                .flat_map(|found| found.results);
            rows.map(|row| row.text).collect()
        }

        /// Write `document` in the space `repo`, and run what it sends.
        async fn write(state: &AppState, repo: &str, document: &str) -> Result<(), String> {
            let effect = {
                let tonk = state.read().await;
                let document = document.to_owned();
                let written =
                    evaluate_body_with_commands(&tonk, repo, "main", None, document, true).await;
                written.map_err(|error| error.to_string())?.1
            };
            run_commands(state, origin(repo), effect).await;
            Ok(())
        }

        /// A space, and whoever writes there from now on an agent.
        async fn agents_space() -> (AppState, String) {
            let state = test_state().await;
            from_hub(&state, ":space/create", json!({ "name": "Garden" })).await;
            let repo = space_subjects(&state).await[0].repo_key().to_owned();
            // The space's providers are put on it once, with the first
            // command, and none has been sent there.
            state.write().await.shared_mut().commands = agent_command_providers();
            (state, repo)
        }

        const NAME: &str = "(select (?space :repo/name ?name))";

        /// What changes who may use a space or what it is called waits for the
        /// person, and what else the document says waits with it.
        #[dialog_common::test]
        async fn an_agents_key_commands_are_held_and_nothing_is_written() {
            let (state, repo) = agents_space().await;
            write(
                &state,
                &repo,
                "(concept :demo/title :the xyz.demo/title :as text)",
            )
            .await
            .unwrap();
            let named = read(&state, &repo, NAME).await;
            for command in [
                format!("(:tonk/rename-repository! {{:space {repo} :name \"Theirs\"}})"),
                "(:member/expel! {:member did:key:zAda})".to_string(),
                format!("(:tonk/invite! {{:space {repo} :time 1.0}})"),
            ] {
                let document = format!("(assert (id:1 :demo/title \"Beside\"))\n{command}");
                let refused = write(&state, &repo, &document).await;
                assert!(refused.is_err(), "{command}");
                let beside = read(&state, &repo, "(select (id:1 :demo/title ?title))").await;
                assert_eq!(beside, [] as [&str; 0], "{command}");
                assert_eq!(read(&state, &repo, NAME).await, named, "{command}");
            }
        }

        /// Nor does a rule send one for it. The rule is a plain write, and so is
        /// what sets it off; the command it sends then reaches no handler, where
        /// the same rule of a person's reaches it.
        #[dialog_common::test]
        async fn an_agents_rule_sends_no_key_command() {
            let _turn = turn().await;
            let hear = |_: CommandEnv, command: ExpelMember| async move {
                HEARD
                    .lock()
                    .unwrap()
                    .push((command.member.to_string(), None));
                Ok(Changes::new())
            };
            for (providers, reaches) in [
                (CommandProviders::new(), true),
                (CommandProviders::for_agents(), false),
            ] {
                let (state, repo) = agents_space().await;
                let listening = providers.answering::<ExpelMember, _, _>(Surface::Both, hear);
                state.write().await.shared_mut().commands = listening;
                let rule = "(concept :demo/title :the xyz.demo/title :as text)\n\
                    (induce {:when #{(?this :demo/title _)}\n\
                    :assert #{(?this :member/expel! {:member did:key:zAda})}})";
                let set_off = "(assert (id:1 :demo/title \"Theirs\"))";
                for document in [rule, set_off] {
                    write(&state, &repo, document).await.unwrap();
                }
                assert_eq!(!heard().is_empty(), reaches);
            }
        }

        /// The step of `mcp/integration/worker.test.mjs`: a component an agent
        /// installs is there.
        #[dialog_common::test]
        async fn an_agent_installs_a_component() {
            let (state, repo) = agents_space().await;
            let install = "(:library/install! {:component tonk:library/notebook :time 1.0})";
            write(&state, &repo, install).await.unwrap();
            let tonk = state.read().await;
            let query = "(select (?notebook :notebook/title ?title))".to_owned();
            let answer = evaluate_body(&tonk, &repo, "main", query, false)
                .await
                .unwrap();
            assert_eq!(answer.diagnostics, []);
        }
    }
}
