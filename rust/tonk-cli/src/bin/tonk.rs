//! `tonk` — local-only CLI for reading and writing tonk facts
//! via Dialog notation.
//!
//! The mutating verb is `eval`: it consumes a notation document
//! and runs the analyze → query → plan → commit pipeline against
//! the selected space's site. The other subcommands (`identity`,
//! `guide`, `schema`, `migrate`) are read-only or one-shot setup
//! helpers.

use std::io::Write as _;
use std::path::PathBuf;

use clap::{Args, CommandFactory as _, Parser, Subcommand};

use tonk_cli::Coded;
use tonk_cli::Rows;
use tonk_cli::auto_sync;
use tonk_cli::blob::{self, AddOutcome as BlobAddOutcome};
use tonk_cli::context::SpaceContext;
use tonk_cli::data_ops;
use tonk_cli::elements;
use tonk_cli::eval::{self, Source};
use tonk_cli::invite::{self, InviteOutcome};
use tonk_cli::listing::{self, Listing};
use tonk_cli::migrate::{self, Mode as MigrateMode};
use tonk_cli::output::Format;
use tonk_cli::remote::{self, AddOutcome, RemoteRecord, UpstreamOutcome};
use tonk_cli::render;
use tonk_cli::sync::{self, SyncOutcome};
use tonk_cli::transfer;
use tonk_cli::views;
use tonk_cli::{ExitCode, agents, context, guide, identity, schema, site};
use tonk_cli::{eprint, eprintln, print, println};

const CLI_INDEX: &str = "\
usage: tonk [--space <name>] [-v] <command> [<args>]

A space is a synced store of facts about entities. A concept is a schema:
an entity that matches one is an instance with typed fields. Views render
instances. Reads and writes are notation, evaluated against the space
(see 'tonk help notation').

working in an existing space
Run 'tonk show' once if you need the schema. Inspect only the concept or
entity relevant to the task, make the requested change, and check the write's
local verification and push status. Avoid querying every concept or reading
every guide before acting. See 'tonk help tutorial' for the workflow.

start a space (see also: tonk help spaces)
   space      List spaces, create one, or bind this directory to one
   join       Connect this CLI with a scoped tool invitation

examine state
   status     Where you are: space, branch, sync, authority
   show       Describe the schema, a concept, an entity, or a view
   query      Read the instances of a concept
   log        List revisions, or the changes recorded for a concept
   render     Render a view to HTML
   outline    Show the displays of a page as JSON

write facts
   assert     Create an instance of a concept, or update fields on one
   retract    Retract a field, or a whole instance
   restore    Start a branch at a saved revision and switch to it
   branch     List local branches
   switch     Select a local branch
   eval       Evaluate a notation document: anything the verbs can't say

define
   concept    List concepts, or define one with typed fields
   view       List views, or author one for a concept
   element    List custom elements, or define one from a JS module

collaborate (see also: tonk help sync)
   invite     Create an invite URL granting access to this space
   pull       Pull the active branch from its upstream
   push       Push the active branch to its upstream
   remote     List or manage remotes

'tonk help -a' lists every command; 'tonk help -g' lists the guides
(glossary, notation, spaces, tutorial, sync, views, events,
and built-in elements). See 'tonk help <command>'
or 'tonk help <guide>' for details.
";

#[derive(Parser, Debug)]
#[command(
    name = "tonk",
    version,
    propagate_version = true,
    disable_help_subcommand = true,
    override_help = CLI_INDEX
)]
struct Cli {
    /// Operate on this space instead of the active directory binding.
    /// Precedence: --space > TONK_SPACE > `tonk space use` in the nearest
    /// ancestor directory.
    #[arg(long, global = true, value_name = "NAME")]
    space: Option<String>,

    /// Print full error chains: every layer of context down to the
    /// root cause, not just the outermost message.
    #[arg(long, short = 'v', global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

/// Whether `--verbose` was passed; read by the error printers. A process
/// global rather than a threaded parameter because errors are printed from
/// dozens of leaf match arms that otherwise never see the parsed `Cli`.
/// A path argument, resolved against the invoking process's working
/// directory: the daemon runs commands from `/`.
fn client_path(raw: &str) -> Result<PathBuf, std::convert::Infallible> {
    Ok(tonk_cli::invocation::absolute(raw))
}

static VERBOSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Subcommand, Debug)]
enum DaemonCommand {
    /// Run the daemon until it is idle (what a command starts).
    Run,
    /// Print the running daemon's state, or nothing when none runs.
    Status,
    /// Hold the daemon up until this command is interrupted.
    Lease,
    /// Stop the running daemon and wait until it has gone.
    Stop,
    /// Print the daemon's log: what it wrote outside any command.
    Log,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// The process that runs space commands between invocations (started
    /// by the CLI)
    #[command(hide = true)]
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    /// Show help for a command or built-in guide
    #[command(hide = true)]
    Help {
        /// List every command, including plumbing commands.
        #[arg(short = 'a', long = "all", conflicts_with_all = ["guides", "name"])]
        all: bool,
        /// List the built-in guides.
        #[arg(short = 'g', long = "guides", conflicts_with_all = ["all", "name"])]
        guides: bool,
        /// Command or guide name.
        #[arg(value_name = "COMMAND|GUIDE")]
        name: Option<String>,
    },
    /// Summarize application concepts, or describe a concept, entity, or view
    Show {
        /// Concept, view, entity bookmark, or entity URI.
        #[arg(value_name = "NAME")]
        name: Option<String>,
        /// Entity bookmark or URI when NAME is a concept.
        #[arg(value_name = "ENTITY", requires = "name")]
        entity: Option<String>,
        /// Emit versioned camelCase JSON.
        #[arg(long, conflicts_with = "notation")]
        json: bool,
        /// Emit re-submittable schema notation.
        #[arg(long, conflicts_with = "json")]
        notation: bool,
        /// Include runtime concepts and all fields in the text overview.
        #[arg(long, conflicts_with_all = ["name", "json", "notation"])]
        all: bool,
    },

    /// Report how local main relates to its upstream and its current hash
    ///
    /// Prints `synced`, `ahead`, `behind`, `diverged`, or
    /// `no-upstream`, followed by the current local tree hash. Read-only —
    /// fetches the upstream head without merging.
    #[command(after_help = "Examples:\n  tonk status\n  tonk status --json")]
    Status {
        /// Emit versioned camelCase JSON.
        #[arg(long)]
        json: bool,
    },

    /// List the active branch's revisions, or recorded concept changes
    ///
    /// Every commit is a revision: who made it, its edition (causal
    /// depth), and the revisions it built on. With a concept, lists the
    /// claims recorded on that concept's fields instead — one row per
    /// assert or retract, grouped by revision, newest first. Read-only;
    /// reads the history dialog keeps in the branch's own tree, so a
    /// pulled space carries its history with it.
    #[command(
        after_help = "Examples:\n  tonk log\n  tonk log task\n  tonk log task alice\n  tonk log task --revision 12@<origin>\n  tonk log task --json"
    )]
    Log {
        /// Concept whose recorded changes to list.
        #[arg(value_name = "CONCEPT")]
        concept: Option<String>,
        /// Entity bookmark or URI to narrow CONCEPT's changes to.
        #[arg(value_name = "ENTITY", requires = "concept")]
        entity: Option<String>,
        /// Only what this one revision recorded, as `<edition>@<origin>`
        /// from `tonk log`.
        #[arg(long, value_name = "VERSION")]
        revision: Option<String>,
        /// How many revisions to list, newest first.
        #[arg(long, value_name = "N", default_value_t = 20)]
        limit: usize,
        /// Emit versioned camelCase JSON.
        #[arg(long)]
        json: bool,
    },

    /// Start a new branch at a saved revision and switch to it
    ///
    /// Uses the exact historical tree without replaying changes. Keeps the
    /// previous branch and its history. The new branch is local and has no
    /// upstream. Accepts a log version or tree hash retained by this device;
    /// older log entries without a saved signed head cannot be checked out.
    #[command(
        after_help = "Examples:\n  tonk restore --revision 12@<origin> --dry-run\n  tonk restore --revision 12@<origin>\n  tonk --space garden restore --revision '#<hash>'\n  tonk branch\n  tonk switch main"
    )]
    Restore {
        /// Saved version (<edition>@<origin>) or tree hash.
        #[arg(long, value_name = "REVISION")]
        revision: String,
        /// Preview the checkout without creating or switching branches.
        #[arg(long)]
        dry_run: bool,
        /// Emit a versioned JSON checkout receipt.
        #[arg(long)]
        json: bool,
    },

    /// List local branches and mark the active one
    Branch {
        /// Emit versioned JSON.
        #[arg(long)]
        json: bool,
    },

    /// Switch to an existing local branch
    Switch {
        /// Branch to select, as listed by `tonk branch`.
        #[arg(value_name = "BRANCH")]
        branch: String,
    },

    // -- author -------------------------------------------------------
    /// Define a concept with typed fields
    Concept {
        /// Emit versioned camelCase JSON when listing.
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        command: Option<ConceptCommand>,
    },

    /// Define a view for a concept
    View {
        /// Emit versioned camelCase JSON when listing.
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        command: Option<ViewCommand>,
    },

    /// Define a custom element a view can use
    Element {
        /// Emit versioned camelCase JSON when listing.
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        command: Option<ElementCommand>,
    },

    // -- data ---------------------------------------------------------
    /// Create an instance of a concept, or update fields on one
    ///
    /// With no entity, mints a new instance of the concept (every
    /// non-optional field required); with an entity, asserts
    /// superseding claims on it (only the named fields change, and
    /// the entity must already match the concept). The flags after
    /// `<CONCEPT>` are built at runtime from the concept's own
    /// schema — run `tonk assert <concept> --help` to see them.
    // `--help` is deliberately NOT handled by clap here
    // (`disable_help_flag`): with clap's automatic `-h`/`--help`
    // left on, it would intercept a trailing `--help` before it
    // ever reached `rest`, so `tonk assert task --help` would show
    // this static text instead of `task`'s real flags. Disabling
    // it routes any `--help`/`-h` after `<CONCEPT>` into `rest`,
    // where `data_ops::assert_op` builds the concept's own dynamic
    // `clap::Command` and renders its help instead.
    #[command(
        disable_help_flag = true,
        after_help = "Safe to re-run: identical fields are a no-op.\n\nExamples:\n  tonk assert task --title \"Write the plan\" --done false\n  tonk assert task <ENTITY> --done true\n  tonk assert task --help"
    )]
    Assert {
        /// Name of the concept to assert against. Omit it with
        /// `--help` to see the generic update workflow.
        #[arg(value_name = "CONCEPT", allow_hyphen_values = true)]
        concept: Option<String>,
        /// Optional entity (a leading non-flag token selects the
        /// supersede form) followed by schema-derived `--field
        /// value` flags, captured raw (including a bare `--help`)
        /// so the dynamic per-concept parser — not clap's static
        /// subcommand parser — decides how to handle them.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        rest: Vec<String>,
    },

    /// Read instances of a concept, every field bound
    ///
    /// Reads matching instances through a dialog query — nothing commits.
    #[command(
        after_help = "Examples:\n  tonk query task\n  tonk query task --where 'title=Draft launch email' --where done=false\n  tonk query task --json"
    )]
    Query {
        /// Name of the concept to query.
        #[arg(value_name = "CONCEPT")]
        concept: String,
        /// Exact text/boolean equality; repeat for AND. Many fields match a value.
        #[arg(long = "where", value_name = "FIELD=VALUE")]
        filters: Vec<String>,
        /// Emit matching instances as a JSON array instead of notation.
        #[arg(long)]
        json: bool,
    },

    /// Retract a field, or a whole instance
    ///
    /// A retraction is itself an assertion — a claim invalidating an
    /// old one — not a deletion. Omit `--field` to retract the whole
    /// instance; on a many-cardinality field, `--field` retracts
    /// every value (value-level retraction is not yet surfaced).
    #[command(
        after_help = "Examples:\n  tonk retract task alice --field done\n  tonk retract task alice"
    )]
    Retract {
        /// Name of the concept the instance belongs to.
        #[arg(value_name = "CONCEPT")]
        concept: String,
        /// Bookmark name or `did:key:…` entity URI of the instance.
        #[arg(value_name = "ENTITY")]
        entity: String,
        /// Retract just this field instead of the whole instance.
        #[arg(long)]
        field: Option<String>,
        /// Print the notation document without evaluating it.
        #[arg(long)]
        notation: bool,
        #[command(flatten)]
        write: WriteArgs,
    },

    // -- power --------------------------------------------------------
    /// Evaluate a Dialog notation document
    ///
    /// The escape hatch for anything the verbs don't cover: rules,
    /// multi-form documents, joins and retractions. `tonk help notation` documents the grammar.
    ///
    /// Given several files, evaluates them in order as one commit, so a
    /// set of documents kept in git can be re-run on every change: facts
    /// that already hold commit nothing.
    Eval(EvalArgs),

    /// Render a view to HTML, headlessly
    ///
    /// Give a path like `/notebook` or a view shorthand.
    /// Route grammar: `{model}` (directory), `{entity}@{model}`
    /// (one entity), `{entity}@{model}!{view}` (explicit `show`
    /// facet, e.g. `label`). Writes HTML to stdout unless
    /// `--out <file>` is given.
    #[command(
        after_help = "Examples:\n  tonk render tonk/space\n  tonk render person\n  tonk render person:alice@person\n  tonk render person:alice@person!label --out alice.html"
    )]
    Render {
        /// A path or a view (e.g. `person:alice@person!card`).
        #[arg(value_name = "ROUTE")]
        route: String,
        /// Write the HTML to this file instead of stdout.
        #[arg(long, value_name = "PATH", value_parser = client_path)]
        out: Option<PathBuf>,
    },

    /// Show the displays of a page as JSON
    Outline {
        /// A path or a view, as for `tonk render`.
        route: String,
    },

    // -- collab -------------------------------------------------------
    /// Create an invite URL granting access to this space
    ///
    /// Mints a UCAN delegation chain over the local repo. The
    /// default form is audience-open: anyone holding the URL can
    /// claim by redelegating from the embedded ephemeral key.
    ///
    /// The link is built on the remote's own origin, so the
    /// recipient lands on the deployment that actually serves the
    /// repo — and that origin's shortcut service can shorten it.
    #[command(
        after_help = "Examples:\n  tonk invite\n  tonk invite --remote prod\n  tonk invite --no-remote\n  tonk invite --no-shorten"
    )]
    Invite {
        /// Override the URL prefix the invite is built against.
        /// Defaults to `/join` on the resolved remote's origin, or
        /// to the canonical base when no single remote resolves.
        #[arg(long, value_name = "URL")]
        base_url: Option<String>,

        /// Embed a registered remote's URL in the invite so
        /// the claimer auto-configures the same access service
        /// after redeeming. Argument is the remote's local
        /// name (as registered with `tonk remote add`).
        /// Defaults to the only registered remote when there
        /// is exactly one.
        #[arg(long, value_name = "NAME", conflicts_with = "no_remote")]
        remote: Option<String>,

        /// Mint an invite carrying no `remote=`, even when remotes
        /// are registered. The recipient joins with no upstream and
        /// wires one by hand. The link still sits on the resolved
        /// remote's origin — only the embedded endpoint is dropped.
        /// Also the way past the several-remotes error, which falls
        /// back to the canonical base. The mint still syncs this
        /// repo to its own upstream if it has one.
        #[arg(long)]
        no_remote: bool,

        /// Mint a seed-free invite for this exact recipient root DID.
        #[arg(long, value_name = "DID")]
        recipient_root: Option<String>,

        /// Print the long invite URL instead of shortening it.
        /// Shortening is a live PUT to the link's own origin, so
        /// this is the way to mint offline, against a deployment
        /// with no shortcut service, or without touching the
        /// canonical base when no remote resolves. Also settable
        /// as TONK_NO_SHORTEN.
        #[arg(long)]
        no_shorten: bool,
    },

    /// Connect the CLI with a scoped tool invitation from Tonk.
    Join {
        /// Tool connection link copied from Tonk. Omit with --space to resume.
        url: Option<String>,
        /// Override the local name (defaults to the pulled space's synced name).
        #[arg(long)]
        name: Option<String>,
        /// Self-reported connection label shown in the issuing account's settings.
        #[arg(long, requires = "url")]
        agent_name: Option<String>,
        /// Stable installation identity (32 lowercase hex characters)
        /// instead of a random one, for a setup recreated on every run
        /// such as CI, so repeated joins confirm one installation.
        #[arg(long, value_name = "ID", requires = "url", hide = true)]
        installation: Option<String>,
        /// Only join through this Tonk deployment origin; by default the
        /// link's own deployment is used. Overrides TONK_CONNECTION_ORIGIN.
        #[arg(long, value_name = "ORIGIN", requires = "url")]
        via: Option<String>,
    },

    /// Push the active local branch to its upstream
    #[command(after_help = "Examples:\n  tonk push")]
    Push,

    /// Pull the active local branch from its upstream
    #[command(after_help = "Examples:\n  tonk pull")]
    Pull,

    /// List or manage remotes
    Remote {
        /// Emit versioned camelCase JSON when listing.
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        command: Option<RemoteCommand>,
    },

    // -- setup --------------------------------------------------------
    /// List or manage spaces
    #[command(name = "space")]
    Space {
        /// Emit versioned camelCase JSON when listing.
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        command: Option<SpaceCommand>,
    },

    /// Show (or reset) the local profile DID
    ///
    /// With `--reset`, sets the on-disk profile aside and creates a
    /// fresh identity. Hidden from the command list: needed once,
    /// ever, mostly when debugging delegation.
    #[command(
        hide = true,
        after_help = "Examples:\n  tonk identity\n  tonk identity --reset"
    )]
    Identity {
        /// Set the on-disk profile aside and create a new one, which has no
        /// access to existing repos without re-delegation.
        #[arg(long)]
        reset: bool,
    },

    /// Store and inspect content-addressed blobs (images, files)
    #[command(hide = true)]
    Blob {
        /// Emit versioned camelCase JSON when listing.
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        command: Option<BlobCommand>,
    },

    /// Export local main's artifacts as CSV
    ///
    /// Writes to stdout unless `--out <file>` is given. One row per
    /// artifact, which is the bulk path out of a space: `tonk query`
    /// answers a question, this copies everything.
    #[command(
        hide = true,
        after_help = "Examples:\n  tonk export\n  tonk export --out data.csv"
    )]
    Export {
        /// Write the CSV to this file instead of stdout.
        #[arg(long, value_name = "PATH", value_parser = client_path)]
        out: Option<PathBuf>,
        /// Branch to export (defaults to the active branch). Branches migrate
        /// separately, so an upgrade covers each in turn.
        #[arg(long, value_name = "NAME")]
        branch: Option<String>,
    },

    /// Import artifacts from a CSV file onto the active branch
    ///
    /// Commits each row as an assertion. The inverse of `tonk export`,
    /// and the bulk path in.
    #[command(hide = true, after_help = "Examples:\n  tonk import data.csv")]
    Import {
        /// The CSV file to read (`the,of,as,is` columns).
        #[arg(value_name = "PATH", value_parser = client_path)]
        file: PathBuf,
        /// Branch to import onto (defaults to the active branch).
        #[arg(long, value_name = "NAME")]
        branch: Option<String>,
        #[command(flatten)]
        write: WriteArgs,
    },

    /// Convert a legacy carry directory
    ///
    /// Hidden from the command list. Each subcommand is run once, from
    /// written instructions, and then never again.
    #[command(hide = true)]
    Migrate {
        #[command(subcommand)]
        command: MigrateCommand,
    },

    /// Show or toggle anonymous usage telemetry
    ///
    /// `status` (default) prints the effective state and why;
    /// `on` / `off` persist the choice.
    #[command(
        hide = true,
        after_help = "Examples:\n  tonk telemetry\n  tonk telemetry off"
    )]
    Telemetry {
        /// One of: status, on, off. Omit for status.
        #[arg(value_name = "ACTION")]
        action: Option<TelemetryAction>,
    },

    /// Update tonk to the latest release
    ///
    /// Upgrades installs made by the install script. Copies installed
    /// via npm or nix are left to those tools.
    #[command(
        hide = true,
        after_help = "Examples:\n  tonk update\n  tonk update --disable-check"
    )]
    Update {
        /// Stop checking for new releases in the background.
        #[arg(long, conflicts_with = "enable_check")]
        disable_check: bool,
        /// Resume checking for new releases in the background.
        #[arg(long)]
        enable_check: bool,
    },
}

#[derive(Subcommand, Debug)]
enum AgentsCommand {
    /// Write the claim's Markdown to stdout
    ///
    /// What bare `tonk space agents` runs. `--json` lives here rather than on
    /// the parent because on the parent it could be passed alongside
    /// `set`, where it meant nothing and had to be rejected at runtime.
    #[command(after_help = "Examples:\n  tonk space agents get\n  tonk space agents get --json")]
    Get {
        /// Include the repository subject and observed revision.
        #[arg(long)]
        json: bool,
    },

    /// Assert a Markdown document on the selected space's repository subject
    Set {
        /// Markdown file to assert, or `-` for stdin.
        #[arg(value_name = "PATH", default_value = "AGENTS.md")]
        path: PathBuf,
        #[command(flatten)]
        write: WriteArgs,
    },
}

#[derive(Subcommand, Debug)]
enum RemoteCommand {
    /// Register a UCAN-S3 access-service remote
    ///
    /// Writes the dialog remote handle and the meta-branch
    /// `Remote` concept browsers read. When no upstream is wired
    /// yet, the new remote becomes `main`'s upstream (an existing
    /// upstream is never touched — re-point with `set-upstream`).
    #[command(
        after_help = "Examples:\n  tonk remote add prod https://access.example.com --revocation-url https://artifacts.example.com/revocations"
    )]
    Add {
        /// Local name for the remote.
        #[arg(value_name = "NAME")]
        name: String,
        /// UCAN access-service endpoint URL.
        #[arg(value_name = "URL")]
        url: String,
        /// Immutable-artifact relay used for invitation revocations.
        #[arg(long, value_name = "URL")]
        revocation_url: Option<String>,
        /// Override the remote's subject DID. Defaults to the
        /// local repository's DID — matches the worker's
        /// convention.
        #[arg(long, value_name = "DID")]
        subject: Option<String>,
    },

    /// Wire local main's upstream to <remote>/main
    #[command(after_help = "Examples:\n  tonk remote set-upstream prod")]
    SetUpstream {
        /// Name of the remote to track.
        #[arg(value_name = "REMOTE")]
        remote: String,
    },
}

#[derive(Subcommand, Debug)]
enum SpaceCommand {
    /// Create (or adopt) a space, register it, and use it here
    ///
    /// New spaces are local-only. To work on a hosted browser space,
    /// copy its scoped invitation from Tonk and run `tonk join`.
    ///
    /// The site lands in the canonical store
    /// (`~/Library/Application Support/tonk/spaces/<name>` on macOS)
    /// unless --site points elsewhere. --site aimed at an existing
    /// site directory adopts it instead of creating fresh — the
    /// migration path for pre-registry `.tonk/` dirs.
    #[command(
        after_help = "Examples:\n  tonk space new garden\n  tonk space new work --site ~/work/site\n  tonk space new proj --site ~/proj/.tonk"
    )]
    New {
        /// Space name ([a-z0-9][a-z0-9-_]*).
        #[arg(value_name = "NAME")]
        name: String,
        /// Store the site at this directory instead of the
        /// canonical location.
        #[arg(long, value_name = "PATH", value_parser = client_path)]
        site: Option<PathBuf>,
    },

    /// Use a space in this directory and its descendants
    ///
    /// Stores only a pointer in the central registry; space data stays
    /// in its central site directory. A nested binding overrides this
    /// one. Pin one invocation with --space or TONK_SPACE instead.
    ///
    #[command(after_help = "Examples:\n  tonk space use garden")]
    Use {
        /// A registered space name.
        #[arg(value_name = "NAME")]
        name: String,
    },

    /// Attach one local-only space to an account selected in Tonk
    #[command(
        after_help = "Example:\n  tonk space link garden\n  tonk space link garden --no-open"
    )]
    Link {
        /// Registered local-only space name.
        #[arg(value_name = "NAME")]
        name: String,
        /// Print the approval URL without opening a browser.
        #[arg(long)]
        no_open: bool,
        /// Use an explicit Tonk approval page (for staging or local development).
        #[arg(long, value_name = "URL")]
        via: Option<String>,
    },

    /// Pin one or more concepts' directories on the space home
    Home {
        /// Concept name(s) to surface, in order.
        #[arg(value_name = "CONCEPT", required = true)]
        models: Vec<String>,
        /// Print the notation document without evaluating it.
        #[arg(long)]
        notation: bool,
        #[command(flatten)]
        write: WriteArgs,
    },

    /// Read or update the AGENTS.md claim carried by this space
    Agents {
        #[command(subcommand)]
        command: Option<AgentsCommand>,
    },

    /// Re-root a space under a fresh key, keeping data and history
    ///
    /// The recovery for lost space keys, or the deliberate retirement
    /// of a subject. Every fact and the whole history stay in place;
    /// the space's identity file is replaced, the old one is archived
    /// beside it, and the first commit under the new key records the
    /// transplant so the seam stays visible.
    ///
    /// Everything minted for the old subject stops working: invites,
    /// member grants, hosting. The new identity remains local-only;
    /// configure an authorized remote before sharing fresh invites.
    #[command(
        after_help = "Examples:\n  tonk space transplant garden\n  tonk space transplant garden --in-place"
    )]
    Transplant {
        /// Registered space name.
        #[arg(value_name = "SPACE")]
        name: String,
        /// Operate on the site directory directly instead of copying
        /// it aside to `<site>.pre-transplant` first.
        #[arg(long)]
        in_place: bool,
    },

    /// Delete a space and its data from disk
    ///
    /// This destroys the space's facts, not just its registration.
    /// It asks for confirmation first, and says whether the data is
    /// listed in your account directory (so you can pull it again) or
    /// local-only (so it is gone for good).
    ///
    /// To stop a directory from resolving to a space without touching
    /// any data, use `tonk space unbind`. To drop the registration but
    /// keep the data, use --keep-data.
    #[command(
        after_help = "Examples:\n  tonk space rm garden\n  tonk space rm garden --yes\n  tonk space rm garden --keep-data"
    )]
    Rm {
        /// Space name to delete.
        #[arg(value_name = "NAME")]
        name: String,
        /// Unregister the space but leave its data on disk.
        ///
        /// The data then belongs to no space: `tonk space` reports
        /// it, `tonk space new <name> --site <path>` adopts it back,
        /// and it keeps its canonical name reserved against `tonk
        /// join`.
        #[arg(long)]
        keep_data: bool,
        /// Delete without asking for confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
    },

    /// Unbind a directory from its space (see `tonk space use`)
    ///
    /// Only unlinks the directory: the space stays registered and no
    /// data is touched. `tonk space rm` is the one that deletes.
    ///
    /// Matches exactly: run from the directory that was bound,
    /// not a subdirectory of it.
    #[command(after_help = "Examples:\n  tonk space unbind\n  tonk space unbind ~/old-project")]
    Unbind {
        /// Directory to unbind. Default: the current directory. Pass
        /// an absolute path to clear an entry whose directory no
        /// longer exists — a vanished directory can't canonicalize,
        /// so a relative path never matches it.
        #[arg(value_name = "PATH", value_parser = client_path)]
        path: Option<PathBuf>,
    },
}

/// The one-time conversions.
///
/// The move of a space or an account from tonk 0.5, which its person asks
/// for, and that of a pre-tonk directory.
#[derive(Subcommand, Debug)]
enum MigrateCommand {
    /// Migrate the selected space from an earlier tonk, for everyone in it
    ///
    /// A space that tonk 0.5 wrote can only be read before that. This is for
    /// good, and for everyone who shares the space: who still uses the earlier
    /// tonk has to update it to go on. Nothing is changed before the last step
    /// is done.
    #[command(after_help = "Examples:\n  tonk migrate space\n  tonk --space garden migrate space")]
    Space,

    /// Migrate the account signed in to here, for all devices of it
    #[command(after_help = "Examples:\n  tonk migrate account")]
    Account,

    /// Move a pre-tonk .carry/ directory to .tonk/
    ///
    /// Walks up from `$PWD` to find the source unless `--from` is
    /// supplied; the destination is always a sibling `.tonk/` of
    /// the source.
    #[command(
        after_help = "Examples:\n  tonk migrate carry\n  tonk migrate carry --from ../old --move"
    )]
    Carry {
        /// Explicit source `.carry/` directory. Default: walk up
        /// from `$PWD`.
        #[arg(long, value_name = "PATH", value_parser = client_path)]
        from: Option<PathBuf>,

        /// Move instead of copy. Atomic rename on the same
        /// filesystem; copy + delete fallback otherwise.
        #[arg(long = "move")]
        do_move: bool,
    },
}

#[derive(Subcommand, Debug)]
enum BlobCommand {
    /// Ingest a file and print its blob:<hash> reference
    ///
    /// Asserts content-type (and file name) facts. Like every other
    /// write verb, pulls before and pushes after when an upstream is
    /// configured.
    ///
    /// `--dry-run` reports the type, size, and name that would be
    /// asserted, and no `blob:<hash>`: the hash is a property of the
    /// imported bytes, so producing one would mean importing them and
    /// then declining to commit the metadata that finds them again.
    #[command(
        after_help = "Examples:\n  tonk blob add photo.png\n  tonk blob add data.bin --type application/octet-stream\n  tonk blob add photo.png --dry-run"
    )]
    Add {
        /// File to ingest.
        #[arg(value_name = "FILE", value_parser = client_path)]
        file: PathBuf,
        /// Override the MIME type (default: inferred from extension).
        #[arg(long = "type", value_name = "MIME")]
        content_type: Option<String>,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Write a blob's bytes to stdout
    #[command(after_help = "Examples:\n  tonk blob cat blob:zAbc...")]
    Cat {
        /// The blob:<hash> reference.
        #[arg(value_name = "BLOB_URI")]
        reference: String,
    },
}

#[derive(Subcommand, Debug)]
enum ConceptCommand {
    /// Assert a new concept with typed attributes
    ///
    /// A field `one` is part of the concept's record: an instance has every
    /// one of them. A field `many` is in no record, holds any number of
    /// values, and each assert adds one. `tonk assert <name> --help` shows
    /// the typed flags right after this succeeds.
    #[command(
        after_help = "Types: text, entity, natural, integer... run with a bad type to see the list.\n\nExamples:\n  tonk concept add habit --field name:text:one --field target:text:one --description \"a tracked habit\"\n  tonk concept add note --field body:text:one --field tag:text:many"
    )]
    Add {
        /// Name for the concept, `habit` or `health/habit`.
        #[arg(value_name = "NAME")]
        name: String,
        /// One field as `<field>:<type>:<cardinality>`; repeatable.
        #[arg(long = "field", value_name = "FIELD:TYPE:CARD", required = true)]
        fields: Vec<String>,
        /// Human description for the concept.
        #[arg(long, value_name = "TEXT")]
        description: Option<String>,
        /// Print the notation document without evaluating it.
        #[arg(long)]
        notation: bool,
        #[command(flatten)]
        write: WriteArgs,
    },
}

#[derive(Subcommand, Debug)]
enum ViewCommand {
    /// Assert a declarative view for a concept
    ///
    /// A first detail or directory view is auto-surfaced when the home is
    /// blank. --home explicitly replaces an existing home.
    #[command(
        after_help = "Examples:\n  tonk view add habit --template '[:b ?name]'\n  tonk view add habit --kind directory --home --template '[:ul ... (distinct [:li ?name])]'"
    )]
    Add {
        /// The concept this view renders.
        #[arg(value_name = "CONCEPT")]
        model: String,
        /// The markup, one form of notation: `[:li ?title]`, where `?title`
        /// is the field of that name. A directory draws every one of them, a
        /// row each: `[:ul ... (distinct [:li ?title])]`.
        #[arg(
            long,
            value_name = "MARKUP",
            conflicts_with = "template_file",
            required_unless_present = "template_file"
        )]
        template: Option<String>,
        /// Read the template from a file instead.
        #[arg(long, value_name = "PATH", value_parser = client_path)]
        template_file: Option<PathBuf>,
        /// Which `show` facet to author (ui, directory, label, title).
        #[arg(long, value_enum, default_value_t = ViewKindArg::Detail)]
        kind: ViewKindArg,
        /// Atomically replace the current home with this concept's directory.
        #[arg(long)]
        home: bool,
        /// Print the notation document without evaluating it.
        #[arg(long)]
        notation: bool,
        #[command(flatten)]
        write: WriteArgs,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum ViewKindArg {
    Detail,
    Directory,
    Label,
    Title,
}

impl From<ViewKindArg> for tonk_cli::authoring::ViewKind {
    fn from(kind: ViewKindArg) -> Self {
        match kind {
            ViewKindArg::Detail => Self::Detail,
            ViewKindArg::Directory => Self::Directory,
            ViewKindArg::Label => Self::Label,
            ViewKindArg::Title => Self::Title,
        }
    }
}

#[derive(Debug, Subcommand)]
enum ElementCommand {
    /// Define a custom element's methods
    ///
    /// Each method, attribute, getter and setter is a fact of its own, so
    /// re-running this against a tag that already exists changes the ones
    /// named here and leaves the others.
    #[command(
        after_help = "Lifecycle keys: connected, disconnected, adopted, attribute-changed.\nAny other key becomes a method on the element, camelCased.\n\nExamples:\n  tonk element add tally-widget --description 'A running tally' --method-file connected=tally.js\n  tonk element add tally-widget --description 'A running tally' --method 'connected=(self) => { self.textContent = \"hi\"; }'\n  tonk element add tally-widget --description 'A running tally' --getter 'value=(self) => self.textContent'\n  tonk element add tally-widget --description 'A running tally' --method 'bump=(self) => 1' --notation"
    )]
    Add {
        /// The custom element name to define (must contain a hyphen).
        #[arg(value_name = "TAG")]
        tag: String,
        /// What the element is for, in a sentence. Required, the way
        /// a concept's description is.
        #[arg(long, value_name = "TEXT")]
        description: String,
        /// Inline method source: `<name>=<js>`. Repeatable.
        #[arg(long, value_name = "NAME=JS")]
        method: Vec<String>,
        /// Default value for an attribute: `<name>=<value>`. An
        /// instance that does not carry the attribute gets it written
        /// on before `connected` runs. Repeatable.
        #[arg(long, value_name = "NAME=VALUE")]
        attribute: Vec<String>,
        /// A property read: `<name>=<js>`, the JS being
        /// `(self) => …`. Makes `el.<name>` read through the branch's
        /// current definition. Repeatable.
        #[arg(long, value_name = "NAME=JS")]
        getter: Vec<String>,
        /// A property write: `<name>=<js>`, the JS being
        /// `(self, next) => …`. Pair it with `--getter` of the same
        /// name for a read-write property. Repeatable.
        #[arg(long, value_name = "NAME=JS")]
        setter: Vec<String>,
        /// Read a method's source from a file: `<name>=<path>`. Repeatable.
        #[arg(long, value_name = "NAME=PATH")]
        method_file: Vec<String>,
        /// Print the notation document without evaluating it.
        #[arg(long)]
        notation: bool,
        #[command(flatten)]
        write: WriteArgs,
    },
}

/// Split a `<name>=<rest>` flag value on its FIRST `=`, so a method
/// body containing `=` survives.
fn split_method_arg(raw: &str) -> Result<(String, String), String> {
    split_named_arg(raw, "--method/--method-file", false)
}

/// [`split_method_arg`] for `--attribute`, where an EMPTY value is
/// meaningful: `--attribute size=` declares a default of the empty
/// string, which is a real attribute state (`<input disabled="">`) and
/// not the same as declaring no default at all.
fn split_attribute_arg(raw: &str) -> Result<(String, String), String> {
    split_named_arg(raw, "--attribute", true)
}

/// Split a `<name>=<value>` flag, naming `flag` in the error.
fn split_named_arg(
    raw: &str,
    flag: &str,
    allow_empty_value: bool,
) -> Result<(String, String), String> {
    match raw.split_once('=') {
        Some((name, rest)) if !name.is_empty() && (allow_empty_value || !rest.is_empty()) => {
            Ok((name.to_owned(), rest.to_owned()))
        }
        _ => Err(format!(
            "{flag} '{raw}' is malformed; expected <name>=<value>"
        )),
    }
}

/// The switches every write verb takes, matching `tonk eval`'s.
///
/// Flattened rather than repeated so the three stay spelled, defaulted, and
/// documented identically wherever they appear. `tonk assert` is the one
/// write verb that cannot use this: everything after `<CONCEPT>` reaches it
/// raw, so its copies are built by `data_ops::flags`.
#[derive(Args, Debug, Default, Clone, Copy)]
struct WriteArgs {
    /// Analyze, query, and plan the write, then drop the transaction
    /// instead of committing. The branch is left untouched. Implies
    /// `--no-sync`: a preview never touches the remote.
    #[arg(long = "dry-run")]
    dry_run: bool,

    /// Skip the automatic pull-before / push-after that wraps a
    /// committing write when an upstream is configured. The manual
    /// `tonk pull` / `tonk push` flow stays available. Also settable via
    /// the `TONK_NO_SYNC` environment variable.
    #[arg(long = "no-sync")]
    no_sync: bool,

    /// Print the envelope without the matched rows.
    #[arg(short = 'q', long = "quiet")]
    quiet: bool,
}

impl From<WriteArgs> for tonk_cli::data_ops::WriteOptions {
    fn from(args: WriteArgs) -> Self {
        Self {
            dry_run: args.dry_run,
            no_sync: args.no_sync,
            quiet: args.quiet,
            notation: false,
        }
    }
}

impl WriteArgs {
    fn options(self, notation: bool) -> tonk_cli::data_ops::WriteOptions {
        tonk_cli::data_ops::WriteOptions {
            notation,
            ..self.into()
        }
    }
}

#[derive(Args, Debug)]
#[command(
    after_help = "Examples:\n  tonk eval -c '(select (:memory claim-one {:the :xyz.tonk.repo/name :of ?repo :is ?name}))'\n  tonk eval ./doc.clj\n  tonk eval schema.clj posts/*.clj\n  cat doc.clj | tonk eval -\n  tonk eval -c '(select (:memory claim-one {:the :xyz.tonk.repo/name :of ?repo :is ?name}))' --json\n  tonk eval ./doc.clj --home todo\n  tonk eval ./doc.clj --no-sync\n  tonk eval ./doc.clj --dry-run"
)]
struct EvalArgs {
    /// Inline document. Mutually exclusive with the positional
    /// path / `-`.
    #[arg(short = 'c', long = "command", value_name = "DOC")]
    command: Option<String>,

    /// Emit `EvaluateResponse` as pretty JSON instead of notation.
    #[arg(long)]
    json: bool,

    /// Suppress the matches section; emit only the envelope
    /// (notation) or the structured commits-only response (JSON).
    #[arg(short = 'q', long = "quiet")]
    quiet: bool,

    /// Path to a notation document, or `-` to read from stdin.
    /// Omit to read from a piped stdin. Several paths are evaluated
    /// in the order given as one commit: a later document sees what
    /// an earlier one declared, and a rejected one commits nothing.
    #[arg(value_name = "PATH")]
    path: Vec<String>,

    /// Atomically replace the current home with this concept's directory.
    #[arg(long, value_name = "CONCEPT")]
    home: Option<String>,

    /// Skip the automatic pull-before / push-after that wraps a
    /// committing eval when an upstream is configured. The manual
    /// `tonk pull` / `tonk push` flow stays available. Also
    /// settable via the `TONK_NO_SYNC` environment variable.
    #[arg(long = "no-sync")]
    no_sync: bool,

    /// Run the document without committing: analyze, query, and
    /// plan, then drop the transaction. Query matches are returned
    /// and the summary says what would be written; the branch is left
    /// untouched. Implies `--no-sync` (a preview never touches the
    /// remote). Mirrors the worker's `transact=false` preview the
    /// notebook editor uses to render results as you type.
    #[arg(long = "dry-run")]
    dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum TelemetryAction {
    Status,
    On,
    Off,
}

/// Static command/subcommand names for telemetry. Only these strings
/// (never argument values) are ever reported.
fn descriptor(command: &Command) -> (&'static str, Option<&'static str>) {
    match command {
        Command::Help { .. } => ("help", None),
        Command::Space { command, .. } => (
            "space",
            Some(match command {
                None => "list",
                Some(SpaceCommand::New { .. }) => "new",
                Some(SpaceCommand::Use { .. }) => "use",
                Some(SpaceCommand::Link { .. }) => "link",
                Some(SpaceCommand::Transplant { .. }) => "transplant",
                Some(SpaceCommand::Rm { .. }) => "rm",
                Some(SpaceCommand::Unbind { .. }) => "unbind",
                Some(SpaceCommand::Home { .. }) => "home",
                Some(SpaceCommand::Agents { command }) => match command {
                    None | Some(AgentsCommand::Get { .. }) => "agents-get",
                    Some(AgentsCommand::Set { .. }) => "agents-set",
                },
            }),
        ),
        Command::Daemon { .. } => ("daemon", None),
        Command::Identity { .. } => ("identity", None),
        Command::Eval(_) => ("eval", None),
        Command::Show { .. } => ("show", None),
        Command::Query { .. } => ("query", None),
        Command::Assert { .. } => ("assert", None),
        Command::Retract { .. } => ("retract", None),
        Command::Migrate { command } => (
            "migrate",
            Some(match command {
                MigrateCommand::Space => "space",
                MigrateCommand::Account => "account",
                MigrateCommand::Carry { .. } => "carry",
            }),
        ),
        Command::Export { .. } => ("export", None),
        Command::Outline { .. } => ("outline", None),
        Command::Render { .. } => ("render", None),
        Command::Import { .. } => ("import", None),
        Command::Push => ("push", None),
        Command::Pull => ("pull", None),
        Command::Status { .. } => ("status", None),
        Command::Log { .. } => ("log", None),
        Command::Restore { .. } => ("restore", None),
        Command::Branch { .. } => ("branch", None),
        Command::Switch { .. } => ("switch", None),
        Command::Invite { .. } => ("invite", None),
        Command::Join { .. } => ("join", None),
        Command::Remote { command, .. } => (
            "remote",
            Some(match command {
                None => "list",
                Some(RemoteCommand::Add { .. }) => "add",
                Some(RemoteCommand::SetUpstream { .. }) => "set-upstream",
            }),
        ),
        Command::Concept { command, .. } => (
            "concept",
            Some(match command {
                None => "list",
                Some(ConceptCommand::Add { .. }) => "add",
            }),
        ),
        Command::View { command, .. } => (
            "view",
            Some(match command {
                None => "list",
                Some(ViewCommand::Add { .. }) => "add",
            }),
        ),
        Command::Element { command, .. } => (
            "element",
            Some(match command {
                None => "list",
                Some(ElementCommand::Add { .. }) => "add",
            }),
        ),
        Command::Telemetry { .. } => ("telemetry", None),
        Command::Update { .. } => ("update", None),
        Command::Blob { command, .. } => (
            "blob",
            Some(match command {
                None => "list",
                Some(BlobCommand::Add { .. }) => "add",
                Some(BlobCommand::Cat { .. }) => "cat",
            }),
        ),
    }
}

/// Whether a command opens the active space and should name it again
/// if the operation fails.
fn uses_active_space(command: &Command) -> bool {
    matches!(
        command,
        Command::Eval(_)
            | Command::Show { .. }
            | Command::Query { .. }
            | Command::Assert { .. }
            | Command::Retract { .. }
            | Command::Export { .. }
            | Command::Render { .. }
            | Command::Outline { .. }
            | Command::Import { .. }
            | Command::Push
            | Command::Pull
            | Command::Status { .. }
            | Command::Log { .. }
            | Command::Restore { .. }
            | Command::Branch { .. }
            | Command::Switch { .. }
            | Command::Invite { .. }
            | Command::Remote { .. }
            | Command::Blob { .. }
            | Command::Concept { .. }
            | Command::View { .. }
            | Command::Element { .. }
    )
}

fn main() {
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    // A space command goes to the daemon before this process opens
    // anything: no runtime, telemetry, registry or profile.
    if forwardable(&argv)
        && let tonk_cli::daemon::Forwarded::Exited(code) = tonk_cli::daemon::forward(argv.clone())
    {
        std::process::exit(code);
    }
    if is_daemon_run(&argv) {
        std::process::exit(run_daemon());
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: could not start the async runtime: {error}");
            std::process::exit(ExitCode::IoError.into_raw());
        }
    };
    let code = runtime.block_on(async {
        if let Some(code) = daemon_command(&argv).await {
            return code;
        }
        run(argv).await
    });
    std::process::exit(code);
}

/// Whether `argv` is a command the daemon runs: every command that
/// touches a space or the profile. What stays here touches neither: help,
/// the daemon's own commands, the telemetry setting, and `tonk update`,
/// which replaces this binary (a newer build's commands then start a
/// daemon of their own).
fn forwardable(argv: &[std::ffi::OsString]) -> bool {
    match Cli::try_parse_from(argv) {
        Ok(Cli {
            command: Some(command),
            ..
        }) => !matches!(
            command,
            Command::Help { .. }
                | Command::Daemon { .. }
                | Command::Telemetry { .. }
                | Command::Update { .. }
        ),
        _ => false,
    }
}

/// Whether `command` changes the profile or its account, so a daemon must
/// not keep serving from what it opened before.
fn changes_profile(command: &Command) -> bool {
    matches!(
        command,
        Command::Identity { reset: true }
            | Command::Join { .. }
            | Command::Migrate { .. }
            | Command::Space {
                command: Some(
                    SpaceCommand::Link { .. }
                        | SpaceCommand::Transplant { .. }
                        | SpaceCommand::Rm { .. }
                ),
                ..
            }
    )
}

fn is_daemon_run(argv: &[std::ffi::OsString]) -> bool {
    matches!(
        Cli::try_parse_from(argv),
        Ok(Cli {
            command: Some(Command::Daemon {
                command: DaemonCommand::Run
            }),
            ..
        })
    )
}

/// Run the daemon on a runtime of several threads: each command runs on a
/// thread of its own, driven by it.
fn run_daemon() -> i32 {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(tonk_cli::daemon::STACK)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => return ExitCode::IoError.into_raw(),
    };
    let handler: tonk_cli::daemon::Handler = std::sync::Arc::new(|argv| Box::pin(run(argv)));
    runtime.block_on(tonk_cli::daemon::run(
        handler,
        tonk_cli::auto_sync::background(),
    ))
}

/// Run `tonk daemon …`, or `None` for any other command.
async fn daemon_command(argv: &[std::ffi::OsString]) -> Option<i32> {
    let Ok(Cli {
        command: Some(Command::Daemon { command }),
        ..
    }) = Cli::try_parse_from(argv)
    else {
        return None;
    };
    Some(match command {
        // Started before any runtime; see `run_daemon`.
        DaemonCommand::Run => run_daemon(),
        DaemonCommand::Status => {
            if let Some(status) = tonk_cli::daemon::status() {
                print!("{status}");
            }
            0
        }
        DaemonCommand::Lease => match tonk_cli::daemon::lease() {
            Some(mut lease) => {
                println!("leased");
                let mut line = String::new();
                let _ = std::io::Read::read_to_string(&mut lease, &mut line);
                0
            }
            None => print_error("no daemon could be started").into_raw(),
        },
        DaemonCommand::Log => {
            if let Some(log) = tonk_cli::daemon::log() {
                print!("{log}");
            }
            0
        }
        DaemonCommand::Stop => match tonk_cli::daemon::stop() {
            Ok(_) => 0,
            Err(error) => print_error(format!("could not stop the daemon: {error}")).into_raw(),
        },
    })
}

/// Run one command, here or in the daemon for a client.
async fn run(argv: Vec<std::ffi::OsString>) -> i32 {
    let cli = match Cli::try_parse_from(&argv) {
        Ok(cli) => cli,
        Err(error) if error.to_string().to_ascii_lowercase().contains("spot") => {
            eprintln!(
                "error: a retired space command or option was supplied; use `tonk space --help`"
            );
            return ExitCode::ParseError.into_raw();
        }
        Err(error) if tonk_cli::invocation::is_remote() => {
            if error.use_stderr() {
                eprint!("{}", error.render());
            } else {
                print!("{}", error.render());
            }
            return error.exit_code();
        }
        Err(error) => error.exit(),
    };
    let Some(command) = cli.command else {
        print!("{CLI_INDEX}");
        return 0;
    };
    for (retired, replacement) in [
        ("TONK_SPOT", "TONK_SPACE"),
        ("TONK_SPOTS_STATE", "TONK_SPACES_STATE"),
    ] {
        if tonk_cli::invocation::var_os(retired).is_some() {
            eprintln!(
                "error: a retired space environment variable is set; unset it and use {replacement}"
            );
            return ExitCode::ParseError.into_raw();
        }
    }
    VERBOSE.store(cli.verbose, std::sync::atomic::Ordering::Relaxed);
    // `TONK_TRACE=1` turns on the tracing subscriber on stderr. This is
    // the diagnostic for "the remote did not answer": hyper and reqwest
    // emit request-level events, so a stalled command explains itself in
    // a log rather than in a bounded timeout. `RUST_LOG` overrides the
    // filter; without it everything logs at debug — a trace that needs a
    // second variable to say anything is a trap.
    if !tonk_cli::invocation::is_remote()
        && tonk_cli::invocation::var_os("TONK_TRACE")
            .is_some_and(|value| !value.is_empty() && value != "0")
    {
        let _ = tracing_log::LogTracer::init();
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
            )
            .with_writer(std::io::stderr)
            .with_target(true)
            .try_init();
    }
    // The telemetry subcommand itself is never tracked — toggling
    // must not race its own event, and opt-out should be silent.
    let mut recorder = match &command {
        Command::Telemetry { .. } => None,
        command => {
            let (name, subcommand) = descriptor(command);
            tonk_cli::telemetry::begin(name, subcommand).await
        }
    };
    if let (Some(recorder), Command::Eval(args)) = (recorder.as_mut(), &command) {
        recorder.property(
            "source",
            match (&args.command, args.path.as_slice()) {
                (Some(_), _) => "inline",
                (None, []) => "stdin",
                (None, [path]) if path == "-" => "stdin",
                (None, [_]) => "file",
                (None, _) => "files",
            },
        );
        recorder.property("format", if args.json { "json" } else { "notation" });
        recorder.property("dry_run", args.dry_run);
        recorder.property("quiet", args.quiet);
    }

    let started = std::time::Instant::now();
    // `command` is moved by the dispatch below, so ask now.
    let is_update = matches!(&command, Command::Update { .. });
    let report_active_space = uses_active_space(&command);
    let retires = changes_profile(&command);
    let space = cli.space;
    let exit = match command {
        Command::Help { all, guides, name } => print_help(all, guides, name.as_deref()),
        Command::Space { command, json } => space_op(command, json, space.as_deref()).await,
        // Served before dispatch; it never reaches here.
        Command::Daemon { .. } => ExitCode::Success,
        Command::Identity { reset } => identity(reset).await,
        Command::Eval(args) => eval(args, space.as_deref()).await,
        Command::Show {
            name,
            entity,
            json,
            notation,
            all,
        } => show_op(name, entity, json, notation, all, space.as_deref()).await,
        Command::Query {
            concept,
            json,
            filters,
        } => query_op(concept, json, filters, space.as_deref()).await,
        Command::Assert { concept, rest } => assert_cmd(concept, rest, space.as_deref()).await,
        Command::Retract {
            concept,
            entity,
            field,
            notation,
            write,
        } => retract_op(concept, entity, field, notation, write, space.as_deref()).await,
        Command::Migrate { command } => match command {
            MigrateCommand::Space => {
                tonk_cli::trial::converting(migrate_space(space.as_deref())).await
            }
            MigrateCommand::Account => tonk_cli::trial::converting(migrate_account()).await,
            MigrateCommand::Carry { from, do_move } => migrate(from, do_move).await,
        },
        Command::Export { out, branch } => {
            export_op(out, branch.as_deref(), space.as_deref()).await
        }
        Command::Outline { route } => outline_op(route, space.as_deref()).await,
        Command::Render { route, out } => render_op(route, out, space.as_deref()).await,
        Command::Import {
            file,
            branch,
            write,
        } => import_op(file, branch.as_deref(), write, space.as_deref()).await,
        Command::Push => sync_op(SyncOp::Push, space.as_deref()).await,
        Command::Pull => sync_op(SyncOp::Pull, space.as_deref()).await,
        Command::Status { json } => status_op(json, space.as_deref()).await,
        Command::Restore {
            revision,
            dry_run,
            json,
        } => restore_op(&revision, json, dry_run, space.as_deref()).await,
        Command::Branch { json } => branches_op(json, space.as_deref()).await,
        Command::Switch { branch } => switch_op(&branch, space.as_deref()).await,
        Command::Log {
            concept,
            entity,
            revision,
            limit,
            json,
        } => {
            log_op(
                concept.as_deref(),
                entity.as_deref(),
                revision.as_deref(),
                limit,
                json,
                space.as_deref(),
            )
            .await
        }
        Command::Invite {
            base_url,
            remote,
            no_remote,
            recipient_root,
            no_shorten,
        } => {
            mint_invite(
                base_url,
                remote,
                no_remote,
                recipient_root,
                no_shorten,
                space.as_deref(),
            )
            .await
        }
        Command::Join {
            url,
            name,
            agent_name,
            installation,
            via,
        } => {
            join_command(
                url,
                name,
                agent_name.as_deref(),
                installation.as_deref(),
                via.as_deref(),
                space.as_deref(),
            )
            .await
        }
        Command::Remote { command, json } => remote_op(command, json, space.as_deref()).await,
        Command::Blob { command, json } => blob_op(command, json, space.as_deref()).await,
        Command::Concept { command, json } => concept_op(command, json, space.as_deref()).await,
        Command::View { command, json } => view_op(command, json, space.as_deref()).await,
        Command::Element { command, json } => element_op(command, json, space.as_deref()).await,
        Command::Telemetry { action } => telemetry_op(action),
        Command::Update {
            disable_check,
            enable_check,
        } => update(disable_check, enable_check).await,
    };
    if exit != ExitCode::Success && report_active_space {
        print_active_space_context(space.as_deref());
    }
    if retires {
        // The daemon holds the old profile open.
        tonk_cli::daemon::retire();
    }

    let duration = started.elapsed();

    // `tonk update` speaks for itself: a nag mid-update contradicts
    // the command that just ran, and the toggle must stay silent.
    // Run the check alongside the telemetry flush rather than in
    // front of the command, so the marginal cost is one small GET
    // parallel to a request already in flight.
    let check = async {
        if !is_update {
            tonk_cli::update::check().await;
        }
    };
    if tonk_cli::invocation::is_remote() {
        // In the daemon the client is waiting on the exit code, and the
        // telemetry flush and release check report nothing to it.
        if let Some(recorder) = recorder {
            tonk_cli::daemon::after_reply(Box::pin(recorder.finish(exit, duration))).await;
        }
        if !is_update {
            tonk_cli::daemon::after_reply(Box::pin(tonk_cli::update::check())).await;
        }
    } else {
        match recorder {
            Some(recorder) => {
                tokio::join!(recorder.finish(exit, duration), check);
            }
            None => check.await,
        }
    }
    if !is_update {
        tonk_cli::update::nag();
    }

    exit.into_raw()
}

/// `tonk identity` — report this device's profile DID and its root, or start
/// over with `--reset`.
///
/// Provisioning a root is no longer a command of its own. It used to be: an
/// `identity link` action opened a provider-free browser ceremony that minted
/// an anonymous root and printed handoff JSON to paste back. That root looked
/// like an account to its owner and was not one — nothing could revoke it, and
/// nothing backed up what it created. `tonk account login` runs the same
/// handoff with an account behind it.
async fn identity(reset: bool) -> ExitCode {
    let result = if reset {
        identity::reset().await.map(|(profile, kept)| {
            for path in kept {
                println!("kept: {}", path.display());
            }
            profile
        })
    } else {
        identity::open().await
    };
    match result {
        Ok(profile) => {
            println!("device: {}", profile.did());
            match identity::local_root(&profile).await {
                Ok(Some(root)) => println!("account: {}", root.root_did),
                Ok(None) => {
                    println!("account: none (join a space with an invitation from Tonk)")
                }
                Err(error) => return print_failure(error),
            }
            ExitCode::Success
        }
        Err(err) => print_failure(err),
    }
}

/// The sync section, fetching the upstream head to classify against it.
fn sync_context(status: sync::SyncStatus) -> context::SyncContext {
    context::SyncContext::fetched(status.state, status.hash.map(|hash| hash.to_string()))
}

/// `tonk space agents` — read or update claim-backed space instructions.
async fn agents_op(command: Option<AgentsCommand>, space: Option<&str>) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };
    match command.unwrap_or(AgentsCommand::Get { json: false }) {
        AgentsCommand::Get { json } => {
            let claim = match agents::get(&site).await {
                Ok(Some(claim)) => claim,
                Ok(None) => {
                    return if json {
                        print_json(&Rows::new(
                            "tonk.agents-get.v1",
                            Vec::<agents::SpaceAgents>::new(),
                        ))
                    } else {
                        write_stdout("No space-specific instructions; continue with the task.\n")
                    };
                }
                Err(err) => return print_error(format!("could not read AGENTS.md claim: {err:#}")),
            };
            let rendered = if json {
                match serde_json::to_string_pretty(&Rows::new("tonk.agents-get.v1", vec![claim])) {
                    Ok(json) => format!("{json}\n"),
                    Err(err) => {
                        return print_error(format!("could not encode AGENTS.md JSON: {err}"));
                    }
                }
            } else {
                claim.markdown
            };
            let mut stdout = tonk_cli::invocation::stdout();
            if let Err(err) = stdout.write_all(rendered.as_bytes()) {
                return print_error(format!("failed to write stdout: {err}"));
            }
            ExitCode::Success
        }
        AgentsCommand::Set { path, write } => {
            let markdown = if path.as_os_str() == "-" {
                match tonk_cli::invocation::read_stdin_to_end()
                    .await
                    .and_then(|bytes| String::from_utf8(bytes).map_err(std::io::Error::other))
                {
                    Ok(markdown) => markdown,
                    Err(err) => {
                        return print_error(format!("could not read AGENTS.md from stdin: {err}"));
                    }
                }
            } else {
                match std::fs::read_to_string(tonk_cli::invocation::absolute(&path)) {
                    Ok(markdown) => markdown,
                    Err(err) => {
                        return print_error(format!("could not read {}: {err}", path.display()));
                    }
                }
            };
            match agents::set(&site, &markdown, write.into()).await {
                Ok(Some(claim)) => {
                    if write.quiet {
                        println!("asserted AGENTS.md claim");
                    } else {
                        println!(
                            "asserted AGENTS.md claim\nsource: {} {}\nentity: {}\nrevision: {}\nnext: tonk space agents get --json",
                            claim.source, claim.attribute, claim.entity, claim.revision
                        );
                    }
                    ExitCode::Success
                }
                Ok(None) => {
                    println!(
                        "dry run — nothing committed\nwould have asserted the AGENTS.md claim"
                    );
                    ExitCode::Success
                }
                Err(err) => print_error(format!("could not assert AGENTS.md claim: {err:#}")),
            }
        }
    }
}

fn print_existing_space_new(name: &str) -> ExitCode {
    print_error(format!(
        "space '{name}' already exists; the existing space was not changed\n\
         this name may belong to another operation; inspect it with \
         `tonk --space {name} status` and only adopt it after its site and DID match \
         the space you intended\n\
         if this follows an interrupted signed-in create, continue it with:\n  \
         tonk space link {name}\n\
         otherwise choose another name or remove the existing registration explicitly"
    ))
}

/// `tonk space use <name>` — bind this directory to a registered space.
async fn use_op(name: String, flag: Option<&str>) -> ExitCode {
    let store = match tonk_cli::space::SpaceStore::open() {
        Ok(store) => store,
        Err(err) => return print_failure(err),
    };
    let cwd = working_directory();
    let Some(cwd) = cwd else {
        return print_error("could not read the current directory".to_owned());
    };
    match tonk_cli::space::bind(&store, &name, &cwd) {
        Ok(outcome) => {
            let was = outcome
                .previous
                .filter(|previous| previous != &name)
                .map(|previous| format!(" (was {previous})"))
                .unwrap_or_default();
            println!(
                "binding: {name}{was}\ndirectory: {directory}",
                directory = outcome.directory.display(),
            );
            print_active_space_resolution(&store, flag, Some(&cwd));
            println!("next: tonk status");
            ExitCode::Success
        }
        Err(err) => print_failure(err),
    }
}

/// Bare `tonk space` lists; subcommands create, bind, link, or remove.
async fn space_op(command: Option<SpaceCommand>, json: bool, flag: Option<&str>) -> ExitCode {
    let command = match command {
        Some(SpaceCommand::Use { name }) => return use_op(name, flag).await,
        Some(SpaceCommand::Home {
            models,
            notation,
            write,
        }) => return home_op(models, notation, write, flag).await,
        Some(SpaceCommand::Agents { command }) => return agents_op(command, flag).await,
        command => command,
    };
    let store = match tonk_cli::space::SpaceStore::open() {
        Ok(store) => store,
        Err(err) => return print_failure(err),
    };
    let config = match site::default_config() {
        Ok(config) => config,
        Err(error) => return print_failure(error),
    };
    match command {
        Some(
            SpaceCommand::Use { .. } | SpaceCommand::Home { .. } | SpaceCommand::Agents { .. },
        ) => {
            unreachable!("taken above")
        }
        Some(SpaceCommand::New { name, site }) => {
            let Some(cwd) = working_directory() else {
                return print_error("could not read the current directory".to_owned());
            };
            let mut create_config = config.clone();
            create_config.require_account = false;
            create_config.provision_account_spaces = false;
            match tonk_cli::space::create(
                &store,
                &name,
                site.as_deref(),
                Some(&cwd),
                create_config.clone(),
            )
            .await
            {
                Ok(outcome) => {
                    if let Err(error) = tonk_cli::space::bind(&store, &outcome.name, &cwd) {
                        return print_failure(error);
                    }
                    if outcome.adopted {
                        println!(
                            "Registered space '{}' on the site data already at that path",
                            outcome.name
                        );
                    } else {
                        println!("Registered space '{}'", outcome.name);
                    }
                    println!("site: {}", outcome.site.display());
                    println!("DID: {}", outcome.did);
                    println!("binding: {}", cwd.display());
                    print_active_space_resolution(&store, flag, Some(&cwd));
                    ExitCode::Success
                }
                Err(tonk_cli::space::SpaceError::Exists(_)) => print_existing_space_new(&name),
                Err(err) => print_failure(err),
            }
        }
        None => {
            let report = match tonk_cli::inventory::list_local(&store, &config).await {
                Ok(report) => report,
                Err(error) => return print_failure(error),
            };
            for diagnostic in &report.diagnostics {
                eprintln!("warning: {}", sync::or_device_moved(diagnostic));
            }
            if json {
                return print_json(&Rows::new("tonk.space-list.v1", report.rows));
            }
            if report.rows.is_empty() && !report.diagnostics.is_empty() {
                println!("(none of the spaces registered here could be opened)");
            } else {
                println!("{}", tonk_cli::inventory::render(&report.rows));
            }
            let registry = match store.load() {
                Ok(registry) => registry,
                Err(error) => return print_failure(error),
            };
            if !registry.bindings.is_empty() {
                println!();
                println!("directories:");
                for (directory, name) in &registry.bindings {
                    println!("  {}\t{name}", directory.display());
                }
            }
            print_orphaned_sites(&store.orphaned_sites(&registry));
            ExitCode::Success
        }
        Some(SpaceCommand::Link { name, no_open, via }) => {
            match tonk_cli::space_link::execute_browser(
                &store,
                &config,
                &name,
                &tonk_cli::space_link::BrowserLinkOptions {
                    open_browser: !no_open,
                    via,
                },
            )
            .await
            {
                Ok(outcome) => {
                    println!("Linked space '{}' to {}", outcome.name, outcome.account);
                    println!("DID: {}", outcome.subject);
                    println!("site: {}", outcome.site.display());
                    ExitCode::Success
                }
                Err(error) => print_failure(error),
            }
        }
        Some(SpaceCommand::Transplant { name, in_place }) => {
            let mut transplant_config = config.clone();
            transplant_config.require_account = false;
            transplant_config.provision_account_spaces = false;
            match tonk_cli::space::transplant(&store, &name, in_place, transplant_config.clone())
                .await
            {
                Ok(outcome) => {
                    println!("transplanted\t{}\t{}", outcome.name, outcome.did);
                    println!("origin: {}", outcome.origin);
                    println!("site: {}", outcome.site.display());
                    if let Some(backup) = &outcome.backup {
                        println!("backup: {}", backup.display());
                    }
                    println!(
                        "Invites and member grants for the origin subject no longer \
                         apply; share fresh invites."
                    );
                    println!("local-only: configure an authorized remote to sync this space");
                    ExitCode::Success
                }
                Err(error) => print_failure(error),
            }
        }
        Some(SpaceCommand::Rm {
            name,
            keep_data,
            yes,
        }) => space_rm(&store, &config, &name, keep_data, yes).await,
        Some(SpaceCommand::Unbind { path }) => {
            let directory = match path.or_else(working_directory) {
                Some(directory) => directory,
                None => return print_error("could not read the current directory".to_owned()),
            };
            match tonk_cli::space::unbind(&store, &directory) {
                Ok(outcome) => {
                    println!(
                        "unbound {directory} from {name}",
                        directory = outcome.directory.display(),
                        name = outcome.name,
                    );
                    ExitCode::Success
                }
                Err(err) => print_failure(err),
            }
        }
    }
}

fn print_active_space_resolution(
    store: &tonk_cli::space::SpaceStore,
    flag: Option<&str>,
    cwd: Option<&std::path::Path>,
) {
    let env = space_from_environment();
    match store.resolve(flag, env.as_deref(), cwd) {
        Ok(resolved) => println!(
            "active space: {name} ({source})\nsite: {site}",
            name = resolved.name,
            source = resolved.source,
            site = resolved.site.display(),
        ),
        Err(err) => {
            eprintln!("warning: binding saved, but the active space does not resolve: {err}")
        }
    }
}

/// Report canonical site data that no registered space names.
///
/// Silent when there is none, so the common listing stays clean. When
/// there is some it belongs on screen: it is otherwise entirely
/// invisible, and it is the thing that will refuse a later `tonk
/// join` or `tonk account space pull` on the same name.
fn print_orphaned_sites(orphans: &[PathBuf]) {
    if orphans.is_empty() {
        return;
    }
    println!();
    println!("unregistered site data (belongs to no space):");
    for path in orphans {
        println!("  {}", path.display());
    }
    println!("  adopt it with `tonk space new <name> --site <path>`, or delete the directory");
}

/// `tonk space rm` — delete a space's data, or (with --keep-data) just
/// its registration.
///
/// Deleting is the default because the alternative is worse: an
/// unregistered site directory is invisible to every command that
/// reads the registry, yet still holds the canonical name against
/// `tonk join --name` and `tonk account space pull --name`. Making
/// that the accident-shaped path instead of the deliberate one is
/// what this command is for.
async fn space_rm(
    store: &tonk_cli::space::SpaceStore,
    config: &site::SiteConfig,
    name: &str,
    keep_data: bool,
    yes: bool,
) -> ExitCode {
    use tonk_cli::space::{Data, Deletion};

    let registry = match store.load() {
        Ok(registry) => registry,
        Err(err) => return print_failure(err),
    };
    // Resolved up front so the confirmation can name the exact
    // directory it is about to destroy, and so an unknown name fails
    // before anything is inspected or printed.
    let Some(entry) = registry.spaces.get(name) else {
        return print_failure(tonk_cli::space::SpaceError::Unknown {
            name: name.to_owned(),
            available: registry.spaces.keys().cloned().collect(),
            binding: None,
        });
    };
    let site = entry.site.clone();

    if keep_data {
        return match tonk_cli::space::remove(store, name, Data::Keep) {
            Ok(outcome) => {
                println!("Unregistered space '{}'", outcome.name);
                println!("data kept at {}", outcome.site.display());
                println!(
                    "  it belongs to no space now: re-adopt it with \
                     `tonk space new <name> --site {}`,",
                    outcome.site.display()
                );
                println!("  or delete it with `tonk space rm <name>` after re-adopting");
                for directory in &outcome.unbound {
                    println!("unbound {}", directory.display());
                }
                ExitCode::Success
            }
            Err(err) => print_failure(err),
        };
    }

    if !yes {
        // Checked before anything is inspected or printed: there is
        // no one to read a warning addressed to a pipe, and
        // inspecting the site to write it means opening a repository
        // this command was never going to be allowed to delete.
        if !tonk_cli::invocation::stdin().is_terminal() {
            return print_error(format!(
                "refusing to delete '{name}': stdin is not a terminal, so the \
                 confirmation cannot be answered. Pass --yes to delete without \
                 confirming, or --keep-data to unregister without deleting."
            ));
        }
        let recovery = tonk_cli::recovery::inspect(&site, config.clone()).await;
        println!();
        println!("This permanently deletes the space's data from disk:");
        println!("  {}", site.display());
        println!();
        println!("{}", recovery.consequence(name));
        if let Some(hint) = recovery.restore_hint() {
            println!("  {hint}");
        }
        println!();
        if !confirm_by_name(name) {
            // Non-zero: a caller chaining off `tonk space rm` must not
            // read "you declined" as "it is gone".
            println!("Aborted; nothing was deleted.");
            return ExitCode::IoError;
        }
    }

    match tonk_cli::space::remove(store, name, Data::Delete) {
        Ok(outcome) => {
            match outcome.data {
                Deletion::Deleted => {
                    println!("Deleted space '{}' and its data", outcome.name);
                    println!("removed {}", outcome.site.display());
                }
                // Nothing was destroyed, so don't say it was.
                Deletion::AlreadyGone => {
                    println!("Unregistered space '{}'", outcome.name);
                    println!("its data was already gone from {}", outcome.site.display());
                }
                Deletion::Kept => unreachable!("Data::Delete never keeps the site"),
            }
            for directory in &outcome.unbound {
                println!("unbound {}", directory.display());
            }
            ExitCode::Success
        }
        Err(err) => print_failure(err),
    }
}

/// Require the operator to type `name` back, returning whether they
/// did. Callers check for a terminal first.
///
/// Typing the name rather than `y` is deliberate: this is the one
/// tonk command that destroys facts, and the cost of a mistaken
/// keystroke is unbounded. Anything else — a wrong answer, a closed
/// stdin, a write that fails — reads as "no", the only safe way to
/// resolve a confirmation nobody gave.
fn confirm_by_name(name: &str) -> bool {
    print!("Type '{name}' to confirm: ");
    if tonk_cli::invocation::stdout().flush().is_err() {
        return false;
    }
    let mut answer = String::new();
    if tonk_cli::invocation::stdin()
        .read_line(&mut answer)
        .is_err()
    {
        return false;
    }
    answer.trim() == name
}

async fn eval(args: EvalArgs, space: Option<&str>) -> ExitCode {
    let sources = match resolve_source(&args) {
        Ok(s) => s,
        Err(message) => return print_error(message),
    };

    let options = eval::Options {
        format: if args.json {
            Format::Json
        } else {
            Format::Notation
        },
        quiet: args.quiet,
        dry_run: args.dry_run,
        home: args.home.clone(),
    };

    // A dry run never commits, so there's nothing to push; force
    // auto-sync off so a preview can't pull the remote in either.
    let sync = !args.dry_run && auto_sync::enabled(args.no_sync);

    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };
    let session = auto_sync::WriteSession::begin(&site, sync).await;
    match tonk_cli::eval::run_documents(&site, sources, options).await {
        Ok(outcome) => {
            let mut stdout = tonk_cli::invocation::stdout();
            if let Err(e) = stdout.write_all(outcome.stdout.as_bytes()) {
                return print_error(format!("failed to write stdout: {e}"));
            }
            if let Err(e) = stdout.flush() {
                return print_error(format!("failed to flush stdout: {e}"));
            }
            drop(stdout);
            session.finish(outcome.committed).await.warn_eval();
            ExitCode::Success
        }
        Err(err) => {
            eprintln!("{}", err);
            err.exit_code()
        }
    }
}

/// Resolve `-c`, positional path, and stdin into one [`Source`].
///
/// `-c` takes precedence and is incompatible with the positional
/// path (clap doesn't forbid this combination at the schema level
/// because `-c` is a flag and the path is a value, so we check
/// here). A bare `-` positional means stdin; an absent positional
/// means read stdin only when it's piped.
fn resolve_source(args: &EvalArgs) -> Result<Vec<Source>, String> {
    if let Some(text) = &args.command {
        if !args.path.is_empty() {
            return Err("`-c` cannot be combined with a path argument".to_owned());
        }
        return Ok(vec![Source::Inline(text.clone())]);
    }

    match args.path.as_slice() {
        [only] if only == "-" => Ok(vec![Source::Stdin]),
        [] => {
            // Reading from a tty would block forever — surface a
            // helpful error instead.
            if tonk_cli::invocation::stdin().is_terminal() {
                Err("no document supplied: pass `-c <doc>`, a file path, or pipe stdin".to_owned())
            } else {
                Ok(vec![Source::Stdin])
            }
        }
        paths => paths
            .iter()
            .map(|path| {
                if path == "-" {
                    Err("`-` (stdin) cannot be combined with file paths".to_owned())
                } else {
                    Ok(Source::File(tonk_cli::invocation::absolute(path)))
                }
            })
            .collect(),
    }
}

fn print_help(all: bool, guides: bool, name: Option<&str>) -> ExitCode {
    if all {
        println!("commands:");
        for command in Cli::command().get_subcommands() {
            let summary = command
                .get_about()
                .map(ToString::to_string)
                .unwrap_or_default();
            println!("  {:<11} {summary}", command.get_name());
        }
        return ExitCode::Success;
    }
    if guides {
        println!("guides:");
        for topic in guide::TOPICS {
            println!(
                "  {topic:<13} {}",
                guide::description(topic).expect("every topic has a description")
            );
        }
        return ExitCode::Success;
    }
    let Some(name) = name else {
        print!("{CLI_INDEX}");
        return ExitCode::Success;
    };
    if name == "all" {
        print!("{}", guide::GUIDE);
        return ExitCode::Success;
    }
    if let Some(text) = guide::topic(name) {
        print!("{text}");
        return ExitCode::Success;
    }
    let mut root = Cli::command();
    if let Some(command) = root.find_subcommand_mut(name) {
        if let Err(error) = command.print_long_help() {
            return print_error(format!("failed to write stdout: {error}"));
        }
        println!();
        return ExitCode::Success;
    }
    eprintln!(
        "error: no command or guide named '{name}'\ncommands: {}\nguides: {}",
        root.get_subcommands()
            .filter(|command| !command.is_hide_set())
            .map(clap::Command::get_name)
            .collect::<Vec<_>>()
            .join(", "),
        guide::TOPICS.join(", ")
    );
    ExitCode::ParseError
}

/// Selector for the [`sync_op`] handler. Both `tonk push` and
/// `tonk pull` follow the same space-resolution + dispatch path;
/// the only thing that differs is which dialog primitive they
/// call and the verb they print on success.
#[derive(Debug, Clone, Copy)]
enum SyncOp {
    Push,
    Pull,
}

async fn sync_op(op: SyncOp, space: Option<&str>) -> ExitCode {
    let (resolved, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };

    let result = match op {
        // In the daemon, also everything its background sync had queued for
        // this space: the push waits for it and reports what happened.
        SyncOp::Push => auto_sync::push_now(&site).await,
        SyncOp::Pull => sync::pull(&site).await,
    };

    match result {
        Ok(outcome) => {
            print_sync_outcome(op, &outcome);
            ExitCode::Success
        }
        // The service boundary is where access is decided, so its refusal is
        // relayed here rather than pre-empted at resolution: the reason it
        // gave, verbatim, wrapped in a fix read from the roster the replica
        // already holds.
        Err(err @ sync::SyncError::Rejected { .. }) => {
            let sync::SyncError::Rejected { reason, .. } = &err else {
                unreachable!("matched one line above")
            };
            eprintln!(
                "error: {}",
                sync::rejection_report(&site, &resolved.name, reason).await
            );
            err.exit_code()
        }
        Err(err) => print_coded(err),
    }
}

async fn export_op(out: Option<PathBuf>, branch: Option<&str>, space: Option<&str>) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };
    let active = match tonk_cli::branches::active_name(&site).await {
        Ok(name) => name,
        Err(error) => return print_failure(error),
    };
    let branch = branch.unwrap_or(&active);

    let destination = match &out {
        Some(path) => transfer::Destination::File(path.clone()),
        None => transfer::Destination::Stdout,
    };

    match transfer::export_branch(&site, branch, destination).await {
        Ok(bytes) => {
            // The CSV may be on stdout, so status goes to stderr.
            if let Some(path) = out {
                eprintln!("exported {bytes} bytes to {}", path.display());
            } else {
                eprintln!("exported {bytes} bytes");
            }
            ExitCode::Success
        }
        // The reader (e.g. `head`) closed stdout early: exit quietly.
        Err(transfer::TransferError::ReaderClosed) => ExitCode::Success,
        Err(err) => print_coded(err),
    }
}

async fn outline_op(route: String, space: Option<&str>) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };
    match render::outline_target(&site, &route).await {
        Ok(tree) => print_json(&tree),
        Err(err) => print_failure(err),
    }
}

async fn render_op(route: String, out: Option<PathBuf>, space: Option<&str>) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };

    match render::render_target(&site, &route).await {
        Ok(html) => match &out {
            Some(path) => match std::fs::write(path, &html) {
                Ok(()) => {
                    eprintln!("rendered {} bytes to {}", html.len(), path.display());
                    ExitCode::Success
                }
                Err(e) => print_error(format!("could not write {}: {e}", path.display())),
            },
            None => {
                println!("{html}");
                ExitCode::Success
            }
        },
        Err(err) => print_failure(err),
    }
}

async fn import_op(
    file: PathBuf,
    branch: Option<&str>,
    write: WriteArgs,
    space: Option<&str>,
) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };
    let active = match tonk_cli::branches::active_name(&site).await {
        Ok(name) => name,
        Err(error) => return print_failure(error),
    };
    let branch = branch.unwrap_or(&active);

    if write.dry_run {
        return match transfer::plan_import(&site, branch, &file).await {
            Ok(plan) => {
                println!("dry run — nothing committed");
                if !write.quiet {
                    println!(
                        "would import {} artifact(s) from {} ({} incompatible row(s) skipped)",
                        plan.artifacts,
                        file.display(),
                        plan.skipped
                    );
                }
                ExitCode::Success
            }
            Err(err) => print_coded(err),
        };
    }

    let sync = branch == active && auto_sync::enabled(write.no_sync);
    match auto_sync::around_commit(&site, sync, transfer::import_branch(&site, branch, &file)).await
    {
        Ok(imported) => {
            for line in transfer::left_out(&imported) {
                eprintln!("{line}");
            }
            let from = file.display();
            match &imported.facts.revision {
                None => {
                    println!("nothing imported from {from}");
                    // An empty file is no failure. One that nothing of could
                    // be taken from is.
                    if !imported.facts.left_out.is_empty() {
                        return ExitCode::CommitError;
                    }
                }
                Some(_) if write.quiet => println!("imported"),
                Some(revision) => {
                    println!("imported {from} -> revision {}", revision.edition.value());
                }
            }
            ExitCode::Success
        }
        Err(err) => print_coded(err),
    }
}

fn print_sync_outcome(op: SyncOp, outcome: &SyncOutcome) {
    let verb = match op {
        SyncOp::Push if outcome.advanced => "Pushed",
        SyncOp::Push => "Nothing to push",
        SyncOp::Pull if outcome.advanced => "Pulled",
        SyncOp::Pull => "Already up to date",
    };
    if outcome.advanced {
        println!(
            "{verb}\nbefore: {before}\nafter:  {after}",
            before = render_revision(outcome.before.as_ref()),
            after = render_revision(outcome.after.as_ref()),
        );
    } else {
        println!("{verb}");
    }
}

async fn restore_op(revision: &str, json: bool, dry_run: bool, space: Option<&str>) -> ExitCode {
    use tonk_cli::restore;

    if tonk_cli::revisions::key(revision).is_err() {
        return print_coded(restore::RestoreError::Invalid(revision.into()));
    }
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };
    let plan = match restore::plan(&site, revision).await {
        Ok(plan) => plan,
        Err(error) => return print_coded(error),
    };
    if !dry_run && let Err(error) = restore::apply(&site, &plan).await {
        return print_coded(error);
    }
    if json {
        return print_json(&serde_json::json!({
            "schemaVersion": "tonk.restore.v2",
            "target": plan.target.version().to_string(),
            "tree": plan.target.tree.to_string(),
            "dryRun": dry_run,
            "switched": !dry_run && plan.switches(),
            "previousBranch": plan.previous_branch,
            "branch": plan.branch,
            "before": plan.before.version().to_string(),
            "after": if dry_run { plan.before.version().to_string() } else { plan.target.version().to_string() },
        }));
    }
    if dry_run {
        println!("dry run — no branches created or switched");
    } else if plan.switches() {
        println!("switched to new branch '{}'", plan.branch);
    } else {
        println!("already at {}", plan.target.version());
    }
    println!(
        "revision: {}\nhash: {}",
        plan.target.version(),
        plan.target.tree
    );
    if plan.switches() {
        println!(
            "previous branch: {} (preserved)\nreturn with: tonk switch {}",
            plan.previous_branch, plan.previous_branch
        );
        println!("upstream: none (local branch)");
    }
    ExitCode::Success
}

async fn branches_op(json: bool, space: Option<&str>) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };
    let rows = match tonk_cli::branches::list(&site).await {
        Ok(rows) => rows,
        Err(error) => return print_failure(error),
    };
    if json {
        return print_json(&serde_json::json!({"schemaVersion": "tonk.branch.v1", "rows": rows}));
    }
    for row in rows {
        println!(
            "{} {}  {}",
            if row.active { "*" } else { " " },
            row.name,
            row.revision.as_deref().unwrap_or("empty")
        );
    }
    ExitCode::Success
}

async fn switch_op(branch: &str, space: Option<&str>) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };
    match tonk_cli::branches::switch(&site, branch).await {
        Ok(()) => {
            println!("switched to branch '{branch}'");
            ExitCode::Success
        }
        Err(error) => print_failure(error),
    }
}

async fn log_op(
    concept: Option<&str>,
    entity: Option<&str>,
    revision: Option<&str>,
    limit: usize,
    json: bool,
    space: Option<&str>,
) -> ExitCode {
    use tonk_cli::log;

    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };
    if concept.is_none() && revision.is_none() {
        return match log::revisions(&site, limit).await {
            Ok(rows) if json => print_json(&Rows::new("tonk.log.v1", rows)),
            Ok(rows) => {
                print_revision_log(&rows, limit);
                ExitCode::Success
            }
            Err(err) => print_coded(err),
        };
    }
    let filter = match log::filter_for(&site, concept, entity, revision).await {
        Ok(filter) => filter,
        Err(err) => return print_coded(err),
    };
    match log::changes(&site, &filter, limit).await {
        Ok(rows) if json => print_json(&Rows::new("tonk.log-changes.v1", rows)),
        Ok(rows) => {
            print_change_log(&rows, limit);
            ExitCode::Success
        }
        Err(err) => print_coded(err),
    }
}

fn print_revision_log(rows: &[tonk_cli::log::RevisionRow], limit: usize) {
    let mut listing = Listing::new(
        &["VERSION", "EDITION", "ISSUER", "AUTHORITY", "PARENTS"],
        "no revisions yet; the first write to this space creates one",
    );
    for row in rows {
        listing.push([
            row.version.clone(),
            row.edition.to_string(),
            row.issuer.clone(),
            row.authority.clone(),
            if row.parents.is_empty() {
                listing::ABSENT.to_owned()
            } else {
                row.parents.join(",")
            },
        ]);
    }
    if rows.len() == limit {
        listing.note(format!(
            "showing the newest {limit} revisions; pass --limit to see more"
        ));
    }
    println!("{}", listing.render());
}

fn print_change_log(rows: &[tonk_cli::log::ChangeRow], limit: usize) {
    let mut listing = Listing::new(
        &["VERSION", "CHANGE", "ENTITY", "ATTRIBUTE", "VALUE"],
        "no recorded changes match; `tonk log` lists every revision",
    );
    let mut revisions = 0usize;
    let mut last: Option<&str> = None;
    for row in rows {
        if last != Some(row.version.as_str()) {
            revisions += 1;
            last = Some(row.version.as_str());
        }
        listing.push([
            row.version.clone(),
            row.change.to_owned(),
            row.name.clone().unwrap_or_else(|| row.entity.clone()),
            row.attribute.clone(),
            row.value_text.clone(),
        ]);
    }
    if revisions == limit {
        listing.note(format!(
            "showing the changes of the newest {limit} matching revisions; pass --limit to see more"
        ));
    }
    println!("{}", listing.render());
}

async fn status_op(json: bool, space: Option<&str>) -> ExitCode {
    let (resolved, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };
    // The upstream fetch below is the one live check status makes: when the
    // access service refuses this device's authority (revoked or expired),
    // say so instead of reporting the stored grant as if it still worked.
    let mut access_rejected = None;
    let sync = match sync::status_with_hash(&site).await {
        Ok(status) => sync_context(status),
        // The upstream answered: this version cannot read what it holds.
        Err(sync::SyncError::NewerFormat) => match sync::status_offline(&site).await {
            Ok(sync) => context::SyncContext::newer_format(sync.hash),
            Err(error) => return print_coded(error),
        },
        Err(error) => {
            if let sync::SyncError::Rejected { reason, .. } = &error {
                access_rejected = Some(reason.clone());
            }
            eprintln!("warning: upstream status unavailable: {error}");
            match sync::status_offline(&site).await {
                Ok(sync) => sync,
                Err(error) => return print_coded(error),
            }
        }
    };
    let mut space = SpaceContext::new(&resolved);
    space.branch = match tonk_cli::branches::active_name(&site).await {
        Ok(name) => name,
        Err(error) => return print_failure(error),
    };
    let authority = if site.is_scoped() {
        let binding = match selected_connection_binding(&site.account_store, &resolved) {
            Ok(Some(binding)) => binding,
            Ok(None) => return print_error("connection_binding_missing"),
            Err(error) => return print_failure(error),
        };
        Some(ScopedAuthorityReport {
            kind: match tonk_cli::connections::source_at(&resolved.site) {
                Ok(Some(tonk_cli::connections::ConnectionSource::Terminal(_))) => "terminal-linked",
                Ok(Some(tonk_cli::connections::ConnectionSource::Invitation)) => "invitation",
                Ok(None) => return print_error("connection_binding_missing"),
                Err(error) => return print_failure(error),
            },
            subject: binding.subject,
            recipient: binding.recipient,
            grant_ids: binding.grant_cids,
        })
    } else {
        None
    };
    let access_kind = match &authority {
        Some(authority) if authority.kind == "invitation" => "invite-backed",
        Some(authority) => authority.kind,
        None => match tonk_cli::remote::list(&site).await {
            Ok(remotes) if remotes.is_empty() => "local-only",
            Ok(_) => "legacy",
            Err(error) => return print_failure(error),
        },
    };
    if json {
        return print_json(&StatusReport {
            schema_version: STATUS_SCHEMA_VERSION,
            space,
            sync,
            authority,
            access_kind,
            access_rejected,
        });
    }
    match &access_rejected {
        Some(reason) => {
            println!("access: {access_kind}, rejected by the access service: {reason}")
        }
        None => println!(
            "access: {access_kind} (from the stored grant; the access service checks it on each sync)"
        ),
    }
    if let Some(authority) = &authority {
        println!(
            "authority: {} for {} (recipient {})",
            authority.kind, authority.subject, authority.recipient
        );
    }
    print!("{}{}", space.render(), sync.render());
    ExitCode::Success
}

/// `tonk status --json` combines selected-space, sync, and authority state.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct StatusReport {
    schema_version: &'static str,
    access_kind: &'static str,
    space: SpaceContext,
    sync: context::SyncContext,
    #[serde(skip_serializing_if = "Option::is_none")]
    authority: Option<ScopedAuthorityReport>,
    /// The access service's refusal from this run's upstream fetch, when it
    /// refused. Absent means no refusal was seen, not that access is valid.
    #[serde(skip_serializing_if = "Option::is_none")]
    access_rejected: Option<String>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ScopedAuthorityReport {
    kind: &'static str,
    subject: String,
    recipient: String,
    grant_ids: Vec<String>,
}

const STATUS_SCHEMA_VERSION: &str = "tonk.status.v3";

/// Write `value` to stdout as the pretty JSON every `--json` read prints.
fn print_json<T: serde::Serialize>(value: &T) -> ExitCode {
    match serde_json::to_string_pretty(value) {
        Ok(text) => {
            println!("{text}");
            ExitCode::Success
        }
        Err(err) => print_error(format!("could not encode JSON: {err}")),
    }
}

fn render_revision(revision: Option<&dialog_repository::Revision>) -> String {
    match revision {
        Some(rev) => rev.tree.to_string(),
        None => "~".to_string(),
    }
}

async fn remote_op(command: Option<RemoteCommand>, json: bool, space: Option<&str>) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };
    if site.is_scoped() && command.is_some() {
        return print_error(
            "connection_scope_forbidden: an invitation's remote configuration is fixed by its grants",
        );
    }

    match command {
        Some(RemoteCommand::Add {
            name,
            url,
            revocation_url,
            subject,
        }) => {
            let subject = match subject.as_deref() {
                Some(raw) => match raw.parse() {
                    Ok(did) => Some(did),
                    Err(e) => return print_error(format!("invalid --subject DID '{raw}': {e:?}")),
                },
                None => None,
            };
            match remote::add_with_revocation(
                &site,
                &name,
                &url,
                subject,
                revocation_url.as_deref(),
            )
            .await
            {
                Ok(outcome) => {
                    print_remote_add_outcome(&outcome);
                    // A first remote with no upstream wired is a
                    // foot-gun (writes only auto-sync once an
                    // upstream exists), and add-then-set-upstream is
                    // nearly always performed together — so the
                    // first remote becomes the upstream by default.
                    // An existing upstream is never touched.
                    match remote::upstream_configured(&site).await {
                        Ok(true) => ExitCode::Success,
                        Ok(false) => match remote::set_upstream(&site, &name).await {
                            Ok(upstream) => {
                                print_set_upstream_outcome(&upstream);
                                ExitCode::Success
                            }
                            Err(err) => {
                                eprintln!(
                                    "error: remote added, but wiring it as the upstream \
                                     failed: {err}\nretry with `tonk remote set-upstream {name}`"
                                );
                                err.exit_code()
                            }
                        },
                        Err(err) => {
                            eprintln!(
                                "error: remote added, but checking the upstream failed: {err}\n\
                                 wire it manually with `tonk remote set-upstream {name}`"
                            );
                            err.exit_code()
                        }
                    }
                }
                Err(err) => print_coded(err),
            }
        }
        None => match remote::list(&site).await {
            Ok(records) if json => print_json(&Rows::new("tonk.remote-list.v1", records)),
            Ok(records) => {
                print_remote_list(&records);
                ExitCode::Success
            }
            Err(err) => print_coded(err),
        },
        Some(RemoteCommand::SetUpstream { remote: name }) => {
            match remote::set_upstream(&site, &name).await {
                Ok(outcome) => {
                    print_set_upstream_outcome(&outcome);
                    ExitCode::Success
                }
                Err(err) => print_coded(err),
            }
        }
    }
}

fn print_remote_add_outcome(outcome: &AddOutcome) {
    println!("Added remote '{name}'", name = outcome.name);
    println!("  endpoint: {}", outcome.endpoint);
    if let Some(revocation_url) = &outcome.revocation_url {
        println!("  revocation: {revocation_url}");
    }
    println!("  subject:  {}", outcome.subject);
}

fn print_remote_list(records: &[RemoteRecord]) {
    let mut listing = Listing::new(
        &["NAME", "ENDPOINT", "SUBJECT", "REVOCATION"],
        "no remotes registered; add one with `tonk remote add <name> <url>`",
    );
    for record in records {
        listing.push([
            record.name.clone(),
            record.endpoint.clone(),
            record.subject.to_string(),
            listing::cell(record.revocation_url.as_deref()),
        ]);
    }
    println!("{}", listing.render());
}

async fn blob_op(command: Option<BlobCommand>, json: bool, space: Option<&str>) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };

    match command {
        Some(BlobCommand::Add {
            file,
            content_type,
            write,
        }) => {
            if write.dry_run {
                return match blob::plan(&file, content_type).await {
                    Ok(plan) => {
                        print_blob_add_plan(&plan, write.quiet);
                        ExitCode::Success
                    }
                    Err(err) => print_coded(err),
                };
            }
            let sync = auto_sync::enabled(write.no_sync);
            match auto_sync::around_commit(&site, sync, blob::add(&site, &file, content_type)).await
            {
                Ok(outcome) => {
                    print_blob_add_outcome(&outcome, write.quiet);
                    ExitCode::Success
                }
                Err(err) => print_coded(err),
            }
        }
        Some(BlobCommand::Cat { reference }) => {
            let mut stdout = tonk_cli::invocation::stdout();
            match blob::cat(&site, &reference, &mut stdout).await {
                Ok(_) => ExitCode::Success,
                Err(err) => print_coded(err),
            }
        }
        None => match blob::ls(&site).await {
            Ok(rows) if json => print_json(&Rows::new("tonk.blob-ls.v1", rows)),
            Ok(rows) => {
                print_blob_ls(&rows);
                ExitCode::Success
            }
            Err(err) => print_coded(err),
        },
    }
}

fn print_blob_ls(rows: &[blob::LsRow]) {
    let mut listing = Listing::new(
        &["ENTITY", "CONTENT-TYPE", "NAME"],
        "no blobs on this branch; add one with `tonk blob add <path>`",
    );
    for row in rows {
        listing.push([
            row.entity.as_str().to_owned(),
            listing::cell(row.content_type.as_deref()),
            listing::cell(row.name.as_deref()),
        ]);
    }
    println!("{}", listing.render());
}

fn print_blob_add_outcome(outcome: &BlobAddOutcome, quiet: bool) {
    println!("{}", outcome.entity.as_str());
    if !quiet {
        eprintln!(
            "  content-type: {}, size: {} bytes",
            outcome.content_type, outcome.size
        );
    }
}

/// Report a `--dry-run` add on stderr, leaving stdout empty.
///
/// Stdout carries the `blob:<hash>` reference on a real add, and a dry
/// run has none to give — printing anything there would hand a pipeline
/// a value that does not name a stored blob.
fn print_blob_add_plan(plan: &blob::AddPlan, quiet: bool) {
    if !quiet {
        eprintln!(
            "would add {} ({}, {} bytes); nothing written",
            plan.name, plan.content_type, plan.size
        );
    }
}

fn print_set_upstream_outcome(outcome: &UpstreamOutcome) {
    println!(
        "Set upstream: {local} -> {remote}/{remote_branch}",
        local = outcome.local_branch,
        remote = outcome.remote,
        remote_branch = outcome.remote_branch,
    );
}

async fn mint_invite(
    base_url: Option<String>,
    remote_name: Option<String>,
    no_remote: bool,
    recipient_root: Option<String>,
    no_shorten: bool,
    space: Option<&str>,
) -> ExitCode {
    let (selected, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };

    if site.is_scoped() {
        return print_error("connection_scope_forbidden: create agent invitations in the browser");
    }

    // Resolve the remote first: it decides both what gets embedded as
    // `remote=` and, unless `--base-url` overrides, which origin the
    // link points at. Those two have to stay in step — a link on one
    // deployment carrying a remote on another can't be shortened (the
    // shortcut service is same-origin) and drops the recipient on a
    // deployment that isn't serving the repo.
    //
    // `--no-remote` suppresses only the embedded endpoint. The link
    // still belongs on the remote's origin: moving it to the canonical
    // base is the same split this resolution exists to prevent.
    // Whether `None` below means "the user waved off a choice between
    // several remotes" rather than "this space has none". The first
    // still wants the canonical base; the second has no honest origin
    // to offer.
    let mut declined_an_origin = false;
    let resolved = match remote::resolve(&site, remote_name.as_deref()).await {
        Ok(record) => record,
        // `--no-remote` is the documented way out of the ambiguity
        // error, so it cannot be blocked by one. Nothing picks an
        // origin here, so the canonical base is the honest answer —
        // said out loud, because it may not be the right one.
        Err(remote::RemoteError::AmbiguousRemote(names)) if no_remote => {
            eprintln!(
                "warning: several remotes are registered ({names}); building the link on \
                 {base}\n         name an origin with `--base-url <URL>` if that is wrong",
                base = invite::DEFAULT_BASE_URL,
            );
            declined_an_origin = true;
            None
        }
        Err(err) => {
            // The shared error names `--remote`; `--no-remote` is the
            // other way out, and only the invite path has it.
            let hint = match err {
                remote::RemoteError::AmbiguousRemote(_) => {
                    "\n       or pass `--no-remote` to mint a link that embeds none"
                }
                _ => "",
            };
            return print_error(format!("{err}{hint}"));
        }
    };

    // `--no-remote` keeps the origin and drops the endpoint.
    let embedded = if no_remote { None } else { resolved.clone() };

    // The mint pushes to whatever `main` tracks, which need not be the
    // remote the link embeds. Say so rather than re-route: a deliberate
    // split setup is legitimate, and a silent one is not. No upstream
    // means no push at all, so nothing to diverge from.
    if let Some(record) = &embedded {
        match remote::upstream_remote(&site).await {
            Ok(Some(upstream)) if upstream != record.name => eprintln!(
                "warning: the invite embeds remote '{embedded}' but the repo pushes to \
                 '{upstream}';\n         the recipient may join a deployment that has not \
                 received this data",
                embedded = record.name,
            ),
            Ok(_) => {}
            Err(err) => eprintln!("warning: could not check the branch's upstream: {err}"),
        }
    }

    let base_url = match (base_url, &resolved) {
        (Some(explicit), _) => explicit,
        (None, Some(record)) => match invite::base_url_for_remote(&record.endpoint) {
            Ok(derived) => derived,
            Err(err) => return print_failure(err),
        },
        (None, None) if declined_an_origin => invite::DEFAULT_BASE_URL.to_owned(),
        // A space with no remote has no deployment serving it, so
        // there is no origin a recipient could join it from. Minting
        // against the canonical base would hand them a link to
        // production, which holds none of this data — a share that
        // reads as successful and works for nobody. Refuse instead,
        // and name each way to give the space an origin.
        (None, None) => {
            let name = &selected.name;
            let base = invite::DEFAULT_BASE_URL;
            return print_error(format!(
                "'{name}' has no remote, so there is nowhere to invite anyone to\n\
                 \x20      its data lives only on this device, and a link would point at \
                 {base}, which serves none of it\n\
                 \x20      configure an authorized remote: `tonk remote add <name> <URL> \
                 --revocation-url <URL>`\n\
                 \x20      to mint against a deployment tonk doesn't know about, pass \
                 `--base-url <URL>`"
            ));
        }
    };

    // Carried when the remote names one, absent when it does not. A relay is
    // no longer required to mint: revocations are invocations now, addressed
    // to the access service the invite already carries.
    let revocation_url = resolved
        .as_ref()
        .and_then(|record| record.revocation_url.clone());
    let remote_url = embedded.map(|record| record.endpoint);

    let minted = match recipient_root {
        Some(root) => {
            invite::mint_targeted_with_relay(
                &site,
                Some(&base_url),
                remote_url.as_deref(),
                revocation_url.as_deref(),
                &root,
            )
            .await
        }
        None => {
            invite::mint_with_relay(
                &site,
                Some(&base_url),
                remote_url.as_deref(),
                revocation_url.as_deref(),
            )
            .await
        }
    };

    match minted {
        Ok(mut outcome) => {
            // Shorten against the link's own origin; the long URL is
            // fully functional, so an unreachable shortcut service
            // (offline, dev base) degrades with a warning. Skipping
            // is the only way to mint without a live PUT to that
            // origin — which, with no remote resolved, is production.
            if invite::shorten_enabled(no_shorten) {
                match invite::shorten(&outcome.url).await {
                    Ok(short) => outcome.url = short,
                    Err(err) => eprintln!("warning: could not shorten the invite URL: {err}"),
                }
            }
            print_invite_outcome(&outcome);
            ExitCode::Success
        }
        Err(err) => print_coded(err),
    }
}

fn print_invite_outcome(outcome: &InviteOutcome) {
    println!("{url}", url = outcome.url);
    eprintln!("subject:  {}", outcome.subject);
    eprintln!("audience: {} (ephemeral)", outcome.audience);
}

async fn join_command(
    url: Option<String>,
    name: Option<String>,
    agent_name: Option<&str>,
    installation: Option<&str>,
    via: Option<&str>,
    selected: Option<&str>,
) -> ExitCode {
    if let Some(name) = agent_name
        && let Err(error) = tonk_cli::connections::validate_agent_name(name)
    {
        return print_failure(error);
    }
    if let Some(installation) = installation
        && let Err(error) = tonk_cli::connections::validate_installation(installation)
    {
        return print_failure(error);
    }
    match url {
        Some(url) => {
            if selected.is_some() {
                return print_error(
                    "join with an invitation and --name, or omit the link and use --space to resume",
                );
            }
            match tonk_cli::join::prepare(&url).await {
                Ok(prepared) => {
                    connect_scoped_agent(prepared, name.as_deref(), agent_name, installation, via)
                        .await
                }
                Err(error) => print_failure(error),
            }
        }
        None => {
            let Some(selected) = selected else {
                return print_error(
                    "provide an invitation link, or use `tonk --space NAME join` to resume",
                );
            };
            let store = match tonk_cli::space::SpaceStore::open() {
                Ok(store) => store,
                Err(error) => return print_failure(error),
            };
            let resolved = match store.resolve(Some(selected), None, None) {
                Ok(resolved) => resolved,
                Err(
                    error @ (tonk_cli::space::SpaceError::Unknown { .. }
                    | tonk_cli::space::SpaceError::NothingRegistered),
                ) => {
                    // An interrupted credential import may precede registry publication.
                    // Only the explicitly named canonical marker can resume it.
                    if let Err(error) = tonk_cli::space::validate_name(selected) {
                        return print_failure(error);
                    }
                    let root = store.canonical_site(selected);
                    let binding = match tonk_cli::connections::binding_at(&root) {
                        Ok(Some(binding)) => Some(binding),
                        Ok(None) => None,
                        Err(error) => return print_failure(error),
                    };
                    if name.is_some() {
                        return print_error(
                            "--name applies to a new invitation import; resume with --space only",
                        );
                    }
                    if let Some(binding) = binding {
                        let directory =
                            match tonk_cli::handoff::pending_scoped_directory(&root, &binding.id) {
                                Ok(directory) => directory,
                                Err(error) => return print_failure(error),
                            };
                        return finish_scoped_connection(
                            &store,
                            selected,
                            &root,
                            &binding,
                            directory.as_deref(),
                        )
                        .await;
                    }
                    let state = match tonk_cli::join::OrdinaryState::read(&root) {
                        Ok(Some(state)) => state,
                        Ok(None) => return print_failure(error),
                        Err(error) => return print_failure(error),
                    };
                    if let Err(error) = tonk_cli::space::register_existing_bound(
                        &store,
                        selected,
                        &root,
                        &state.directory,
                    ) {
                        return print_failure(error);
                    }
                    return finish_ordinary_join(&store, selected, &root, state, None).await;
                }
                Err(error) => return print_failure(error),
            };
            let binding = match selected_connection_binding(&store, &resolved) {
                Ok(binding) => binding,
                Err(error) => return print_failure(error),
            };
            if let Some(binding) = binding {
                if name.is_some() {
                    return print_error(
                        "--name applies to a new invitation import; resume with --space only",
                    );
                }
                let directory = match tonk_cli::handoff::pending_scoped_directory(
                    &resolved.site,
                    &binding.id,
                ) {
                    Ok(directory) => directory,
                    Err(error) => return print_failure(error),
                };
                finish_scoped_connection(
                    &store,
                    selected,
                    &resolved.site,
                    &binding,
                    directory.as_deref(),
                )
                .await
            } else {
                match tonk_cli::join::OrdinaryState::read(&resolved.site) {
                    Ok(Some(state)) => {
                        if name.is_some() {
                            return print_error(
                                "--name applies to a new invitation import; resume with --space only",
                            );
                        }
                        finish_ordinary_join(&store, selected, &resolved.site, state, None).await
                    }
                    Ok(None) => print_error(
                        "unsupported_connection_resume: this space has no invitation import to resume. Import a new invitation with `tonk join`. Existing local data is unchanged",
                    ),
                    Err(error) => print_failure(error),
                }
            }
        }
    }
}

/// A public marker chooses the isolated constructor, but never grants authority.
/// Old registry writers may drop the additive field; the outer marker remains.
fn selected_connection_binding(
    store: &tonk_cli::space::SpaceStore,
    resolved: &tonk_cli::space::Resolved,
) -> anyhow::Result<Option<tonk_cli::connections::ConnectionBinding>> {
    let registry = store.load()?;
    let entry = registry
        .spaces
        .get(&resolved.name)
        .ok_or_else(|| anyhow::anyhow!("selected space changed during opening"))?;
    anyhow::ensure!(
        entry.site == resolved.site,
        "selected space changed during opening"
    );
    let marker = tonk_cli::connections::binding_at(&resolved.site)?;
    if let Some(expected) = &entry.connection {
        anyhow::ensure!(
            marker.as_ref() == Some(expected),
            "connection_binding_mismatch"
        );
    }
    Ok(marker)
}

async fn finish_ordinary_join(
    store: &tonk_cli::space::SpaceStore,
    name: &str,
    root: &std::path::Path,
    mut state: tonk_cli::join::OrdinaryState,
    initial_failure: Option<String>,
) -> ExitCode {
    let mut config = match site::default_config() {
        Ok(config) => config,
        Err(error) => return print_failure(error),
    };
    // An ordinary invitation retains its own authority. Reopening must use
    // the same mode as the initial claim, including after a remote failure.
    config.require_account = false;
    let site = match site::TonkSite::open_with(root, config).await {
        Ok(site) => site,
        Err(error) => return print_failure(error),
    };
    let claimed = std::fs::read_to_string(root.join("claimed-invitation"));
    if site.repository.did().to_string() != state.subject
        || !matches!(claimed.as_deref(), Ok(claimed) if claimed == state.invitation)
    {
        return print_error("ordinary_join_binding_mismatch");
    }
    if let Some(reason) = initial_failure {
        let chosen = match tonk_cli::handoff::resolve_ordinary_name(
            &site, store, root, name, &state,
        )
        .await
        {
            Ok(chosen) => chosen,
            Err(error) => return print_failure(error),
        };
        eprintln!("join is retained but remote completion is pending: {reason}");
        eprintln!("space: {chosen}");
        eprintln!("Resume with `tonk --space {chosen} join`.");
        return ExitCode::IoError;
    }
    if state.phase == tonk_cli::join::OrdinaryPhase::PullPending {
        println!("Pulling joined space '{name}'...");
        if let Err(error) = tonk_cli::sync::pull(&site).await {
            eprintln!("Resume with `tonk --space {name} join`.");
            return print_failure(error);
        }
        state.phase = tonk_cli::join::OrdinaryPhase::PublicationPending;
        if let Err(error) = state.save(root) {
            return print_failure(error);
        }
    }
    if state.phase == tonk_cli::join::OrdinaryPhase::PublicationPending {
        if let Err(error) = tonk_cli::sync::push(&site).await {
            eprintln!("Resume with `tonk --space {name} join`.");
            return print_failure(error);
        }
        state.phase = tonk_cli::join::OrdinaryPhase::Ready;
        if let Err(error) = state.save(root) {
            return print_failure(error);
        }
    }
    let name =
        match tonk_cli::handoff::resolve_ordinary_name(&site, store, root, name, &state).await {
            Ok(name) => name,
            Err(error) => {
                eprintln!("Resume with `tonk --space {name} join`.");
                return print_failure(error);
            }
        };
    println!("Joined space '{name}'");
    println!("space: {name}");
    if state.has_remote {
        println!("sync: initial pull and membership publication complete");
    } else {
        println!("sync: no sync remote; local import is ready");
    }
    println!("binding: {}", state.directory.display());
    println!("next: tonk --space {name} status");
    ExitCode::Success
}

async fn connect_scoped_agent(
    prepared: tonk_cli::join::PreparedAgent,
    requested_name: Option<&str>,
    agent_name: Option<&str>,
    installation: Option<&str>,
    via: Option<&str>,
) -> ExitCode {
    async fn import(
        prepared: &tonk_cli::join::PreparedAgent,
        requested_name: Option<&str>,
        agent_name: Option<&str>,
        installation: Option<&str>,
        via: Option<&str>,
    ) -> anyhow::Result<(
        tonk_cli::space::SpaceStore,
        String,
        PathBuf,
        tonk_cli::connections::ConnectionBinding,
        PathBuf,
    )> {
        if let Some(name) = requested_name {
            tonk_cli::space::validate_name(name)?;
        }
        let remote =
            tonk_cli::deployment::discover_connection_remote(&prepared.hint().remote, via).await?;
        let cwd = working_directory()
            .ok_or_else(|| anyhow::anyhow!("could not read the current directory"))?
            .canonicalize()?;
        let validated = tonk_cli::connections::validate_link(prepared.url(), &remote)
            .await?
            .with_directory(&cwd)?;
        let binding = validated.binding().clone();
        let store = tonk_cli::space::SpaceStore::open()?;
        let registry = store.load()?;
        let existing = registry.spaces.iter().find_map(|(name, entry)| {
            entry
                .connection
                .clone()
                .or_else(|| {
                    tonk_cli::connections::binding_at(&entry.site)
                        .ok()
                        .flatten()
                })
                .filter(|known| known.id == binding.id)
                .map(|_| name.clone())
        });
        let name = requested_name
            .map(str::to_owned)
            .or(existing)
            .unwrap_or_else(|| format!("agent-{}", &binding.id[..12]));
        let root = registry
            .spaces
            .get(&name)
            .map(|entry| entry.site.clone())
            .unwrap_or_else(|| store.canonical_site(&name));
        if let Some(entry) = registry.spaces.get(&name) {
            let marker = tonk_cli::connections::binding_at(&entry.site)?;
            anyhow::ensure!(
                marker.as_ref() == Some(&binding),
                "connection_alias_conflict"
            );
            if let Some(known) = &entry.connection {
                anyhow::ensure!(known == &binding, "connection_binding_mismatch");
            }
        }
        if let Some(bound) = registry.bindings.get(&cwd) {
            anyhow::ensure!(
                bound == &name,
                "connection_directory_already_bound: choose another directory"
            );
        }
        let installed = tonk_cli::connections::import_at(&root, &validated, store.clone()).await?;
        tonk_cli::connections::installation_receipt_as(
            &root,
            &binding.id,
            agent_name,
            installation,
        )?;
        if let Some(name) = requested_name {
            tonk_cli::handoff::remember_connection_name(&root, name)?;
        }
        tonk_cli::space::register_connection_bound(&store, &name, &root, None, installed.clone())?;
        Ok((store, name, root, installed, cwd))
    }
    let (store, name, root, binding, cwd) =
        match import(&prepared, requested_name, agent_name, installation, via).await {
            Ok(imported) => imported,
            Err(error) => return print_failure(error),
        };
    finish_scoped_connection(&store, &name, &root, &binding, Some(&cwd)).await
}

async fn finish_scoped_connection(
    store: &tonk_cli::space::SpaceStore,
    name: &str,
    root: &std::path::Path,
    binding: &tonk_cli::connections::ConnectionBinding,
    directory: Option<&std::path::Path>,
) -> ExitCode {
    let site = match tonk_cli::connections::open_bound(root, binding, store.clone()).await {
        Ok(site) => site,
        Err(error) => return print_failure(error),
    };
    if let Err(error) =
        tonk_cli::space::register_connection_bound(store, name, root, None, binding.clone())
    {
        return print_failure(error);
    }
    println!("Confirming agent connection for '{name}'...");
    if let Err(error) = tonk_cli::handoff::confirm_scoped_connection(&site, &binding.id).await {
        if let Some(rejected @ sync::SyncError::Rejected { reason, .. }) =
            error.downcast_ref::<sync::SyncError>()
        {
            eprintln!(
                "error: {}",
                sync::rejection_report(&site, name, reason).await
            );
            return rejected.exit_code();
        }
        eprintln!("Resume with `tonk --space {name} join`.");
        return print_failure(error);
    }
    let name =
        match tonk_cli::handoff::resolve_connection_name(&site, store, root, name, binding).await {
            Ok(name) => name,
            Err(error) => {
                eprintln!("Resume with `tonk --space {name} join`.");
                return print_failure(error);
            }
        };
    if let Err(error) =
        tonk_cli::space::register_connection_bound(store, &name, root, directory, binding.clone())
    {
        return print_failure(error);
    }
    println!("Agent connection confirmed");
    println!("space: {name}");
    println!("next: tonk --space {name} status");
    println!("working instructions: tonk --space {name} space agents get");
    println!("inspect schemas: tonk --space {name} show");
    println!("learn: tonk help tutorial");
    println!(
        "Read the space instructions, then use show once if you need the schema. Inspect only the concept or entity needed for the task, act, and check the write receipt. A verified local read-back needs no extra show. Do not query every concept before starting. If no task is established, ask what the user wants to do."
    );
    ExitCode::Success
}

/// `tonk migrate space`: have the selected space moved from an earlier tonk,
/// and say how far that has come. Run where that is asked for
/// ([`tonk_cli::trial::converting`]).
async fn migrate_space(space: Option<&str>) -> ExitCode {
    let (resolved, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };
    match tonk_cli::migrate::space(&site, |step| eprintln!("{step}")).await {
        Ok(true) => println!("migrated space '{}'", resolved.name),
        Ok(false) => println!("space '{}' has nothing to migrate", resolved.name),
        Err(error) => return print_failure(error),
    }
    ExitCode::Success
}

/// `tonk migrate account`: the same of the account signed in to here.
async fn migrate_account() -> ExitCode {
    const NO_ACCOUNT: &str = "no account is signed in to here";
    let moved = async {
        let config = site::default_config()?;
        let directory = config.profile_directory.clone();
        let profile = site::open_profile(&config.profile_name, directory, false).await?;
        tonk_cli::account_state::enable_progress();
        tonk_cli::account_state::ensure(&profile).await
    };
    match moved.await {
        Ok(outcome) => match (outcome.status, outcome.warning) {
            (tonk_account::AccountStateStatus::Ready, None) => {
                println!("the account is of this release");
                ExitCode::Success
            }
            (tonk_account::AccountStateStatus::Unconfigured, _) => {
                print_error(NO_ACCOUNT.to_owned())
            }
            (_, warning) => print_error(format!(
                "the account was not migrated everywhere yet: {}. Run this again",
                warning.unwrap_or_else(|| "its server did not answer".to_owned())
            )),
        },
        Err(error)
            if error
                .downcast_ref()
                .is_some_and(tonk_account::peer::is_absent) =>
        {
            print_error(NO_ACCOUNT.to_owned())
        }
        Err(error) => print_failure(error),
    }
}

/// `tonk migrate carry`: copy a `.carry/` directory into `.tonk/`.
async fn migrate(from: Option<PathBuf>, do_move: bool) -> ExitCode {
    let cwd = match tonk_cli::invocation::current_dir() {
        Ok(p) => p,
        Err(e) => return print_error(format!("could not determine current directory: {e}")),
    };
    let mode = if do_move {
        MigrateMode::Move
    } else {
        MigrateMode::Copy
    };
    match migrate::run(&cwd, from.as_deref(), mode).await {
        Ok(outcome) => {
            let verb = if outcome.moved { "Moved" } else { "Copied" };
            println!(
                "{verb} {} -> {}",
                outcome.source.display(),
                outcome.destination.display()
            );
            println!("DID: {}", outcome.repo_did);
            println!(
                "register it as a space: `tonk space new <name> --site {}`",
                outcome.destination.display()
            );
            println!(
                "note: any sync remotes from carry's meta branch are preserved on disk; \
                 tonk doesn't read them yet."
            );
            ExitCode::Success
        }
        Err(err) => print_failure(err),
    }
}

/// List user-defined concepts (`tonk concept`), one
/// aligned `name  description` row per concept.
async fn list_concepts_op(site: &site::TonkSite, json: bool) -> ExitCode {
    let concepts = match schema::list_concepts(site).await {
        Ok(c) => c,
        Err(err) => return print_failure(err),
    };
    if json {
        return print_json(&Rows::new("tonk.concept-ls.v1", concepts));
    }
    let mut listing = Listing::new(
        &["NAME", "DESCRIPTION"],
        "this space defines no concepts; add one with `tonk concept add <name> --field <field>:<type>:<card>`",
    );
    for concept in &concepts {
        listing.push([
            concept.name.clone(),
            listing::cell(concept.description.as_deref()),
        ]);
    }
    println!("{}", listing.render());
    ExitCode::Success
}

/// Query every instance of `concept` as rendered by
/// [`data_ops::query`].
async fn query_op(
    concept: String,
    json: bool,
    filters: Vec<String>,
    space: Option<&str>,
) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };

    match data_ops::query_filtered(&site, &concept, json, &filters).await {
        Ok(text) => {
            let mut stdout = tonk_cli::invocation::stdout();
            if let Err(e) = stdout.write_all(text.as_bytes()) {
                return print_error(format!("failed to write stdout: {e}"));
            }
            ExitCode::Success
        }
        Err(err) => print_coded(err),
    }
}

/// Print a single instance of `concept` as rendered by
/// [`data_ops::get`].
async fn get_op(concept: String, entity: String, json: bool, space: Option<&str>) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };

    match data_ops::get(&site, &concept, &entity, json).await {
        Ok(text) => {
            let mut stdout = tonk_cli::invocation::stdout();
            if let Err(e) = stdout.write_all(text.as_bytes()) {
                return print_error(format!("failed to write stdout: {e}"));
            }
            ExitCode::Success
        }
        Err(err) => print_coded(err),
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ShowConceptReport {
    schema_version: &'static str,
    name: String,
    entity: String,
    description: Option<String>,
    fields: Vec<ShowField>,
    views: Vec<String>,
    recipes: Vec<String>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ShowField {
    name: String,
    r#type: String,
    cardinality: String,
    optional: bool,
    description: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ShowEntityReport {
    schema_version: &'static str,
    entity: String,
    facts: Vec<views::EntityFact>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ShowViewReport {
    schema_version: &'static str,
    #[serde(flatten)]
    view: views::ViewSummary,
}

async fn show_op(
    name: Option<String>,
    entity: Option<String>,
    json: bool,
    notation: bool,
    all: bool,
    space: Option<&str>,
) -> ExitCode {
    let (resolved, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };
    let Some(name) = name else {
        if notation {
            return match schema::render(&site).await {
                Ok(text) => write_stdout(&text),
                Err(error) => print_failure(error),
            };
        }
        let concepts = match schema::list_all_concepts(&site).await {
            Ok(concepts) => concepts,
            Err(error) => return print_failure(error),
        };
        if json {
            return print_json(&Rows::new("tonk.show-schema.v1", concepts));
        }
        return write_stdout(&schema::render_overview(&resolved.name, &concepts, all));
    };

    let concept = match schema::find_concept(&site, &name).await {
        Ok(concept) => concept,
        Err(error) => return print_failure(error),
    };
    if let Some(concept) = concept {
        if let Some(entity) = entity {
            return get_op(name, entity, json, space).await;
        }
        if notation {
            return match data_ops::schema_subset(&site, &name).await {
                Ok(text) => write_stdout(&text),
                Err(error) => print_coded(error),
            };
        }
        let view_names = match views::list(&site).await {
            Ok(rows) => rows
                .into_iter()
                .filter(|view| concept.shape.drawn(&view.facet) == view.relation)
                .map(|view| view.name)
                .collect(),
            Err(error) => return print_failure(error),
        };
        let fields = concept
            .field_specs()
            .into_iter()
            .map(|field| ShowField {
                name: field.name,
                r#type: field.value_type,
                cardinality: field.cardinality,
                optional: !field.required,
                description: field.description,
            })
            .collect();
        let name = concept.shape.name.clone();
        let report = ShowConceptReport {
            schema_version: "tonk.show-concept.v1",
            name: name.clone(),
            entity: concept.entity,
            description: concept.description,
            fields,
            views: view_names,
            recipes: match concept.shape.command {
                // It is sent, and none is kept to ask for.
                true => vec![format!("tonk assert {name} --<field> <value>")],
                false => vec![
                    format!("tonk query {name}"),
                    format!("tonk assert {name} --<field> <value>"),
                    format!("tonk assert {name} <entity> --<field> <value>"),
                ],
            },
        };
        if json {
            return print_json(&report);
        }
        println!("concept: {}", report.name);
        if let Some(description) = &report.description {
            println!("description: {description}");
        }
        println!("entity: {}", report.entity);
        println!("fields:");
        for field in &report.fields {
            let optional = if field.optional { " optional" } else { "" };
            println!(
                "  {}\t{}\t{}{}",
                field.name, field.r#type, field.cardinality, optional
            );
        }
        if !report.views.is_empty() {
            println!("views: {}", report.views.join(", "));
        }
        println!("recipes:");
        for recipe in &report.recipes {
            println!("  {recipe}");
        }
        return ExitCode::Success;
    }

    if entity.is_some() {
        return print_error(format!("no concept named '{name}'"));
    }
    let view = match views::describe(&site, &name).await {
        Ok(view) => view,
        Err(error) => return print_failure(error),
    };
    if let Some(view) = view {
        let report = ShowViewReport {
            schema_version: "tonk.show-view.v2",
            view,
        };
        if json {
            return print_json(&report);
        }
        let view = report.view;
        println!("view: {}", view.name);
        println!("model: {}", view.model);
        println!("facet: {}", view.facet);
        println!("relation: {}", view.relation);
        for rule in &view.rules {
            println!("rule: {rule}");
        }
        return ExitCode::Success;
    }
    let facts = match views::facts_for_entity(&site, &name).await {
        Ok(Some(facts)) => facts,
        Ok(None) => return print_error(format!("no concept, view, or entity named '{name}'")),
        Err(error) => return print_failure(error),
    };
    let report = ShowEntityReport {
        schema_version: "tonk.show-entity.v2",
        entity: facts.0.to_string(),
        facts: facts.1,
    };
    if json {
        return print_json(&report);
    }
    println!("entity: {}", report.entity);
    for fact in &report.facts {
        println!("  {}\t{}", fact.attribute, fact.value);
    }
    ExitCode::Success
}

fn write_stdout(text: &str) -> ExitCode {
    let mut stdout = tonk_cli::invocation::stdout();
    match stdout.write_all(text.as_bytes()) {
        Ok(()) => ExitCode::Success,
        Err(error) => print_error(format!("failed to write stdout: {error}")),
    }
}

/// Generic workflow for `tonk assert` before a live concept supplies fields.
const ASSERT_USAGE: &str = "\
Write facts: create an instance, or update fields on an existing entity.

Workflow:
  1. tonk query <CONCEPT> --where <field>=<value> --json
  2. tonk assert <CONCEPT> <ENTITY> --<field> <value>
  3. Check the write's local verification and push status.

A verified receipt confirms the requested fields locally. Read again only if
verification failed or you need another check; UI changes still need rendering.
Use --json for a structured receipt, or --dry-run to preview without committing.

Create:
  tonk assert <CONCEPT> --<required-field> <value> ...

See the live typed flags:
  tonk assert <CONCEPT> --help

Example:
  tonk query task --json
  tonk assert task <ENTITY> --done true
  # Read again only if the write receipt did not verify the requested fields.
  tonk show task <ENTITY> --json
";

/// Split `rest` into the optional entity and the flag argv, then
/// assert via [`data_ops::assert_op`]. A leading non-flag token is
/// always the entity (the supersede form) — an entity reference
/// never starts with `-`, and flag values always follow their
/// flag, so the first token is either a flag or the entity. Same
/// dynamic-flag / `--help` handling as the old `add`/`set`.
async fn assert_cmd(concept: Option<String>, rest: Vec<String>, space: Option<&str>) -> ExitCode {
    let concept = match concept.as_deref() {
        Some("--help") | Some("-h") => {
            print!("{ASSERT_USAGE}");
            return ExitCode::Success;
        }
        Some(name) if name.starts_with('-') => {
            eprintln!("error: expected a concept name, got '{name}'\n\n{ASSERT_USAGE}");
            return ExitCode::AnalyzeError;
        }
        Some(name) => name.to_owned(),
        None => {
            eprintln!("error: missing <CONCEPT>\n\n{ASSERT_USAGE}");
            return ExitCode::AnalyzeError;
        }
    };
    let (entity, argv) = match rest.split_first() {
        Some((first, tail)) if !first.starts_with('-') => (Some(first.clone()), tail.to_vec()),
        _ => (None, rest),
    };
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };

    match data_ops::assert_op(&site, &concept, entity.as_deref(), &argv).await {
        Ok(text) => {
            let mut stdout = tonk_cli::invocation::stdout();
            if let Err(e) = stdout.write_all(text.as_bytes()) {
                return print_error(format!("failed to write stdout: {e}"));
            }
            ExitCode::Success
        }
        Err(err) => print_coded(err),
    }
}

/// Retract a single field, or a whole instance, as rendered by
/// [`data_ops::retract`].
async fn retract_op(
    concept: String,
    entity: String,
    field: Option<String>,
    notation: bool,
    write: WriteArgs,
    space: Option<&str>,
) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };

    match data_ops::retract(
        &site,
        &concept,
        &entity,
        field.as_deref(),
        write.options(notation),
    )
    .await
    {
        Ok(text) => {
            let mut stdout = tonk_cli::invocation::stdout();
            if let Err(e) = stdout.write_all(text.as_bytes()) {
                return print_error(format!("failed to write stdout: {e}"));
            }
            ExitCode::Success
        }
        Err(err) => print_coded(err),
    }
}

/// Author a new concept, as rendered by [`data_ops::concept_add`].
async fn concept_op(command: Option<ConceptCommand>, json: bool, space: Option<&str>) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };

    match command {
        Some(ConceptCommand::Add {
            name,
            fields,
            description,
            notation,
            write,
        }) => {
            match data_ops::concept_add(
                &site,
                &name,
                &fields,
                description.as_deref(),
                write.options(notation),
            )
            .await
            {
                Ok(text) => {
                    let mut stdout = tonk_cli::invocation::stdout();
                    if let Err(e) = stdout.write_all(text.as_bytes()) {
                        return print_error(format!("failed to write stdout: {e}"));
                    }
                    ExitCode::Success
                }
                Err(err) => print_coded(err),
            }
        }
        None => list_concepts_op(&site, json).await,
    }
}

/// Author a declarative view, as rendered by [`data_ops::view_add`].
/// `--template-file` is read here (the thin binary owns I/O); a
/// missing or empty template surfaces as
/// [`tonk_cli::authoring::AuthoringError::EmptyTemplate`] via
/// `data_ops::view_add`'s own check.
async fn view_op(command: Option<ViewCommand>, json: bool, space: Option<&str>) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };

    match command {
        Some(ViewCommand::Add {
            model,
            template,
            template_file,
            kind,
            home,
            notation,
            write,
        }) => {
            let template = match (template, template_file) {
                (Some(inline), _) => inline,
                (None, Some(path)) => match tokio::fs::read_to_string(&path).await {
                    Ok(text) => text,
                    Err(e) => {
                        return print_error(format!(
                            "could not read template file {}: {e}",
                            path.display()
                        ));
                    }
                },
                (None, None) => {
                    return print_error(
                        "one of --template or --template-file is required".to_string(),
                    );
                }
            };
            match data_ops::view_add(
                &site,
                &model,
                kind.into(),
                &template,
                home,
                write.options(notation),
            )
            .await
            {
                Ok(text) => {
                    let mut stdout = tonk_cli::invocation::stdout();
                    if let Err(e) = stdout.write_all(text.as_bytes()) {
                        return print_error(format!("failed to write stdout: {e}"));
                    }
                    ExitCode::Success
                }
                Err(err) => print_coded(err),
            }
        }
        None => list_views_op(&site, json).await,
    }
}

/// Author a custom element definition, as rendered by
/// [`data_ops::element_add`]. `--method-file` is read here (the thin
/// binary owns I/O).
async fn element_op(command: Option<ElementCommand>, json: bool, space: Option<&str>) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };

    match command {
        Some(ElementCommand::Add {
            tag,
            description,
            method,
            method_file,
            attribute,
            getter,
            setter,
            notation,
            write,
        }) => {
            // Inline methods first, then file-backed ones, each in the
            // order given — the notation preserves that order so a
            // `--notation` dry run reads the way it was typed.
            let mut methods: Vec<(String, String)> = Vec::new();
            for raw in &method {
                match split_method_arg(raw) {
                    Ok(pair) => methods.push(pair),
                    Err(message) => return print_error(message),
                }
            }
            for raw in &method_file {
                let (name, path) = match split_method_arg(raw) {
                    Ok(pair) => pair,
                    Err(message) => return print_error(message),
                };
                match tokio::fs::read_to_string(tonk_cli::invocation::absolute(&path)).await {
                    Ok(text) => methods.push((name, text)),
                    Err(e) => {
                        return print_error(format!("could not read method file {path}: {e}"));
                    }
                }
            }
            let mut attributes: Vec<(String, String)> = Vec::new();
            for raw in &attribute {
                match split_attribute_arg(raw) {
                    Ok(pair) => attributes.push(pair),
                    Err(message) => return print_error(message),
                }
            }
            let mut accessors: Vec<Vec<(String, String)>> = Vec::new();
            for (flag, raws) in [("--getter", &getter), ("--setter", &setter)] {
                let mut collected: Vec<(String, String)> = Vec::new();
                for raw in raws.iter() {
                    match split_named_arg(raw.as_str(), flag, false) {
                        Ok(pair) => collected.push(pair),
                        Err(message) => return print_error(message),
                    }
                }
                accessors.push(collected);
            }
            let (getters, setters) = (&accessors[0], &accessors[1]);
            match data_ops::element_add(
                &site,
                &tag,
                &description,
                tonk_cli::shape::Texts {
                    methods: &methods,
                    attributes: &attributes,
                    getters,
                    setters,
                },
                write.options(notation),
            )
            .await
            {
                Ok(text) => {
                    let mut stdout = tonk_cli::invocation::stdout();
                    if let Err(e) = stdout.write_all(text.as_bytes()) {
                        return print_error(format!("failed to write stdout: {e}"));
                    }
                    ExitCode::Success
                }
                Err(err) => print_coded(err),
            }
        }
        None => list_elements_op(&site, json).await,
    }
}

/// Bare `tonk element` — every custom element defined on the branch.
async fn list_elements_op(site: &site::TonkSite, json: bool) -> ExitCode {
    let listed = match elements::list(site).await {
        Ok(v) => v,
        Err(err) => return print_failure(err),
    };
    if json {
        return print_json(&Rows::new("tonk.element-ls.v2", listed));
    }
    let mut listing = Listing::new(
        &["TAG", "ENTITY", "METHODS"],
        "no custom elements on this branch; define one with `tonk element add <tag> --method-file connected=<path>`",
    );
    for row in &listed {
        listing.push([
            row.tag.clone(),
            row.entity.to_string(),
            if row.methods.is_empty() {
                "-".to_string()
            } else {
                row.methods.join(" ")
            },
        ]);
    }
    println!("{}", listing.render());
    ExitCode::Success
}

/// Put one or more concepts' directories on the space home, as
/// rendered by [`data_ops::home`].
async fn home_op(
    models: Vec<String>,
    notation: bool,
    write: WriteArgs,
    space: Option<&str>,
) -> ExitCode {
    let (_, site) = match open_selected(space).await {
        Ok(opened) => opened,
        Err(code) => return code,
    };

    match data_ops::home(&site, &models, write.options(notation)).await {
        Ok(text) => {
            let mut stdout = tonk_cli::invocation::stdout();
            if let Err(e) = stdout.write_all(text.as_bytes()) {
                return print_error(format!("failed to write stdout: {e}"));
            }
            ExitCode::Success
        }
        Err(err) => print_coded(err),
    }
}

/// List the views (`tonk view`), one aligned
/// `name  model  facet  rules` row per view.
async fn list_views_op(site: &site::TonkSite, json: bool) -> ExitCode {
    let listed = match views::list(site).await {
        Ok(v) => v,
        Err(err) => return print_failure(err),
    };
    if json {
        return print_json(&Rows::new("tonk.view-ls.v2", listed));
    }
    let mut listing = Listing::new(
        &["NAME", "MODEL", "FACET", "RULES"],
        "no views on this branch; author one with `tonk view add <concept> --template '[:p ?field]'`",
    );
    for row in &listed {
        listing.push([
            row.name.clone(),
            row.model.clone(),
            row.facet.clone(),
            row.rules.len().to_string(),
        ]);
    }
    println!("{}", listing.render());
    ExitCode::Success
}

fn telemetry_op(action: Option<TelemetryAction>) -> ExitCode {
    use tonk_cli::telemetry;
    match action.unwrap_or(TelemetryAction::Status) {
        TelemetryAction::Status => {
            let settings = telemetry::load();
            let env_off = tonk_analytics::env_opt_out(|key| tonk_cli::invocation::var(key).ok());
            let has_key = tonk_analytics::api_key().is_some();
            let effective = settings.enabled && !env_off && has_key;
            println!("telemetry: {}", if effective { "on" } else { "off" });
            if !settings.enabled {
                println!("  disabled via `tonk telemetry off`");
            }
            if env_off {
                println!("  disabled via DO_NOT_TRACK / TONK_TELEMETRY");
            }
            if !has_key {
                println!("  no API key in this build (nothing is ever sent)");
            }
            ExitCode::Success
        }
        action @ (TelemetryAction::On | TelemetryAction::Off) => {
            let enabled = action == TelemetryAction::On;
            let settings = telemetry::Settings {
                enabled,
                notice_shown: true,
            };
            match telemetry::store(&settings) {
                Ok(()) => {
                    println!("telemetry {}", if enabled { "on" } else { "off" });
                    ExitCode::Success
                }
                Err(e) => print_error(format!("could not persist telemetry setting: {e}")),
            }
        }
    }
}

/// `tonk update` — upgrade in place, or toggle the background check.
async fn update(disable_check: bool, enable_check: bool) -> ExitCode {
    let set_check = match (disable_check, enable_check) {
        (true, _) => Some(false),
        (_, true) => Some(true),
        _ => None,
    };
    match tonk_cli::update::run(set_check).await {
        Ok(message) => {
            println!("{message}");
            ExitCode::Success
        }
        Err(err) => print_error(format!("{err:#}")),
    }
}

fn print_error(message: impl Into<String>) -> ExitCode {
    eprintln!("error: {}", sync::or_device_moved(message.into()));
    ExitCode::IoError
}

/// Render an error the way the active verbosity calls for: the outermost
/// context alone by default, the whole chain (`{:#}`) under `--verbose`.
/// The difference between "failed to load the local root" and the
/// "no mount for did:key:…" that actually explains it.
///
/// A space moved by a newer version of tonk is said whatever wraps it: the
/// outer context names the step that stopped, and only an update helps.
fn failure_text(error: &anyhow::Error) -> String {
    if let Some(newer @ sync::SyncError::NewerFormat) = error.downcast_ref() {
        return newer.to_string();
    }
    // Opened to be moved from an earlier release, it was met by a later one.
    if let Some(dialog_reactor::ReactorError::NewerFormat { .. }) = error.downcast_ref() {
        return sync::SPACE_MOVED.to_owned();
    }
    // A space's pulls and pushes answer the error above, so one of dialog's
    // own is the account's. Any other step met it in what this device
    // stores: the outer context would name a missing or corrupt credential.
    if error
        .chain()
        .any(|cause| tonk_worker_api::says_newer_format(&cause.to_string()))
    {
        let upstream = error.chain().any(|cause| {
            cause.is::<dialog_repository::PullError>() || cause.is::<dialog_repository::PushError>()
        });
        let moved = if upstream {
            sync::ACCOUNT_MOVED
        } else {
            sync::DEVICE_MOVED
        };
        return if VERBOSE.load(std::sync::atomic::Ordering::Relaxed) {
            format!("{moved} ({error:#})")
        } else {
            moved.to_owned()
        };
    }
    if VERBOSE.load(std::sync::atomic::Ordering::Relaxed) {
        format!("{error:#}")
    } else {
        error.to_string()
    }
}

/// Print an [`anyhow::Error`] as `error: …`, honoring `--verbose`.
///
/// Flattens to [`ExitCode::IoError`], so it is for failures that carry no
/// code of their own. A typed error goes through [`print_coded`] instead.
fn print_failure(error: impl Into<anyhow::Error>) -> ExitCode {
    print_error(failure_text(&error.into()))
}

/// Print a typed failure honoring `--verbose`, and return the exit code it
/// carries.
///
/// The two used to be mutually exclusive: [`print_failure`] rendered the
/// whole chain and threw the code away, while the call sites that needed a
/// real code printed the error inline and ignored `--verbose` — so `-v` on
/// any of them produced a byte-identical message, which reads as a broken
/// flag.
fn print_coded(error: impl tonk_cli::Coded) -> ExitCode {
    let code = error.exit_code();
    eprintln!("error: {}", failure_text(&anyhow::Error::new(error)));
    code
}

/// The process's working directory, used only as a key into the
/// binding map. A cwd the OS refuses to report (deleted out from
/// under the process) is not fatal when --space or TONK_SPACE names
/// the active space.
fn working_directory() -> Option<PathBuf> {
    tonk_cli::invocation::current_dir().ok()
}

fn space_from_environment() -> Option<String> {
    tonk_cli::invocation::var(tonk_cli::space::SPACE_ENV)
        .ok()
        .filter(|value| !value.is_empty())
}

/// Print stable local context after a space-scoped command fails. This
/// deliberately does not fetch sync state while handling another
/// error.
fn print_active_space_context(flag: Option<&str>) {
    let Ok(store) = tonk_cli::space::SpaceStore::open() else {
        return;
    };
    let env = space_from_environment();
    let cwd = working_directory();
    if let Ok(resolved) = store.resolve(flag, env.as_deref(), cwd.as_deref()) {
        eprintln!(
            "active space: {name} ({source})\nsite: {site}",
            name = resolved.name,
            source = resolved.source,
            site = resolved.site.display(),
        );
    }
}

/// Resolve the active space (--space > TONK_SPACE > nearest directory
/// binding) and open its site. The cwd is passed in only as a key
/// into the binding map — it never locates site data.
async fn open_selected(
    flag: Option<&str>,
) -> Result<(tonk_cli::space::Resolved, std::sync::Arc<site::TonkSite>), ExitCode> {
    let store = match tonk_cli::space::SpaceStore::open() {
        Ok(store) => store,
        Err(err) => return Err(print_failure(err)),
    };
    let env = space_from_environment();
    let cwd = working_directory();
    // `resolve` is also where a space belonging to a different account is
    // refused, so every command that opens a site inherits that check
    // without asking for it.
    let resolved = match store.resolve(flag, env.as_deref(), cwd.as_deref()) {
        Ok(resolved) => resolved,
        Err(err) => return Err(print_failure(err)),
    };
    let binding = selected_connection_binding(&store, &resolved).map_err(print_failure)?;
    if let Some(binding) = binding {
        return tonk_cli::connections::open_bound(&resolved.site, &binding, store)
            .await
            .map(|site| (resolved, std::sync::Arc::new(site)))
            .map_err(print_failure);
    }
    // The daemon keeps the spaces its commands open.
    let remote = tonk_cli::invocation::is_remote();
    let registry = store.registry_path();
    if remote && let Some(site) = tonk_cli::daemon::sites::get(&resolved.site, &registry) {
        return Ok((resolved, site));
    }
    let mut config = match site::default_config() {
        Ok(config) => config,
        Err(err) => return Err(print_failure(err)),
    };
    match tonk_cli::space_link::uses_local_authority(&resolved.site) {
        Ok(true) => {
            // Browser linking transfers ownership without handing this CLI an
            // account-wide grant. The original local signer remains the
            // narrow authority for this one space's remote operations.
            config.require_account = false;
            config.provision_account_spaces = false;
        }
        Ok(false) => {}
        Err(error) => {
            return Err(print_error(format!(
                "could not read local-space link state: {error:#}"
            )));
        }
    }
    match site::TonkSite::open_with(&resolved.site, config).await {
        Ok(site) => {
            let site = std::sync::Arc::new(site);
            if remote {
                tonk_cli::daemon::sites::put(&resolved.site, &registry, site.clone());
            }
            Ok((resolved, site))
        }
        Err(err) => Err(print_error(format!(
            "could not open the active space: {err:#}"
        ))),
    }
}

#[cfg(test)]
mod failure_text_tests {
    use super::*;

    /// The step that stopped calls the credential missing or corrupt, which
    /// would send someone to replace a good one.
    #[test]
    fn it_asks_for_an_update_when_a_newer_version_moved_this_device() {
        let newer = anyhow::anyhow!(
            "State error: This head needs format level 1, and this release reads up to level 0; \
             upgrade dialog to read it"
        );
        let wrapped = newer
            .context("failed to open profile 'invitation'")
            .context("connection credential is missing or corrupt");
        assert_eq!(failure_text(&wrapped), sync::DEVICE_MOVED);

        // Met on the way to the account's service, nothing on this device
        // was moved.
        let refused = || dialog_corpus::DialogCorpusError::NewerFormat {
            level: 1,
            reads_up_to: 0,
        };
        for upstream in [
            anyhow::Error::new(dialog_repository::PullError::from(refused())),
            anyhow::Error::new(dialog_repository::PushError::from(refused())),
        ] {
            let wrapped = upstream.context("failed to push the account directory");
            assert_eq!(failure_text(&wrapped), sync::ACCOUNT_MOVED);
        }

        let corrupt = anyhow::anyhow!("the key does not decode")
            .context("connection credential is missing or corrupt");
        assert_eq!(
            failure_text(&corrupt),
            "connection credential is missing or corrupt"
        );
    }
}

#[cfg(test)]
mod account_spaces_parser_tests {
    #[test]
    fn account_management_and_root_linking_are_not_cli_commands() {
        for args in [
            vec!["tonk", "account"],
            vec!["tonk", "account", "login"],
            vec!["tonk", "account", "logout"],
            vec!["tonk", "account", "delete"],
            vec!["tonk", "account", "devices"],
            vec!["tonk", "account", "space"],
            vec!["tonk", "link"],
        ] {
            assert!(Cli::try_parse_from(&args).is_err(), "{args:?}");
        }
        for what in ["carry", "space", "account"] {
            assert!(Cli::try_parse_from(["tonk", "migrate", what]).is_ok());
        }
        for args in [
            vec!["tonk", "space", "link", "garden"],
            vec!["tonk", "space", "link", "garden", "--no-open"],
            vec![
                "tonk",
                "space",
                "link",
                "garden",
                "--via",
                "http://127.0.0.1:8080/settings/link",
            ],
        ] {
            assert!(Cli::try_parse_from(args).is_ok());
        }
    }

    #[test]
    fn space_access_has_only_one_way_join() {
        let root = Cli::command();
        assert!(root.find_subcommand("connect").is_none());
        assert!(!CLI_INDEX.contains("   connect "));
        for args in [
            vec!["tonk", "join", "--agent"],
            vec!["tonk", "join", "--no-open"],
            vec!["tonk", "join", "--switch-account", "did:key:account"],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
        assert!(
            Cli::try_parse_from(["tonk", "join", "--via", "https://staging.tonk.xyz"]).is_err(),
            "--via selects a new invitation's deployment, not resume mode"
        );
        assert!(Cli::try_parse_from(["tonk", "connect"]).is_err());
        assert!(Cli::try_parse_from(["tonk", "link", "--no-open"]).is_err());
    }

    #[test]
    fn join_carries_the_exact_invite_and_local_name() {
        let invite = "https://example.test/join?access=proof#secret";
        let cli = Cli::try_parse_from([
            "tonk",
            "join",
            invite,
            "--name",
            "my-agent",
            "--via",
            "https://staging.tonk.xyz",
        ])
        .expect("copied handoff parses");
        assert!(
            matches!(cli.command, Some(Command::Join { url: Some(url), name, via, agent_name: None, .. })
            if url == invite
                && name.as_deref() == Some("my-agent")
                && via.as_deref() == Some("https://staging.tonk.xyz"))
        );
    }

    #[test]
    fn join_keeps_agent_label_separate_from_the_local_alias() {
        let cli = Cli::try_parse_from([
            "tonk",
            "join",
            "https://example.test/agent/#secret",
            "--name",
            "garden",
            "--agent-name",
            "Codex on work laptop",
        ])
        .unwrap();
        assert!(
            matches!(cli.command, Some(Command::Join {name: Some(name), agent_name: Some(label), ..})
            if name == "garden" && label == "Codex on work laptop")
        );
        assert!(
            Cli::try_parse_from([
                "tonk",
                "--space",
                "garden",
                "join",
                "--agent-name",
                "Changed"
            ])
            .is_err()
        );
    }

    #[test]
    fn join_defaults_to_the_synced_space_name() {
        let cli =
            Cli::try_parse_from(["tonk", "join", "https://example.test/join#secret"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Join {
                name: None,
                via: None,
                ..
            })
        ));
    }

    #[test]
    fn interrupted_join_accepts_a_global_space() {
        let cli = Cli::try_parse_from(["tonk", "--space", "agent-space-2", "join"]).unwrap();
        assert_eq!(cli.space.as_deref(), Some("agent-space-2"));
        assert!(matches!(
            cli.command,
            Some(Command::Join {
                url: None,
                via: None,
                ..
            })
        ));
    }

    use super::*;

    #[test]
    fn restore_requires_a_revision_and_accepts_preview_and_receipt_flags() {
        assert!(Cli::try_parse_from(["tonk", "restore"]).is_err());
        let cli = Cli::try_parse_from([
            "tonk",
            "--space",
            "garden",
            "restore",
            "--revision",
            "12@origin",
            "--dry-run",
            "--json",
        ])
        .unwrap();
        assert_eq!(cli.space.as_deref(), Some("garden"));
        assert!(matches!(
            cli.command,
            Some(Command::Restore {
                json: true,
                dry_run: true,
                ..
            })
        ));
    }

    #[test]
    fn every_data_write_parser_accepts_the_shared_switches() {
        for args in [
            vec!["tonk", "space", "agents", "set", "AGENTS.md"],
            vec![
                "tonk",
                "concept",
                "add",
                "note",
                "--field",
                "title:text:one",
            ],
            vec!["tonk", "view", "add", "note", "--template", "[:p ?title]"],
            vec!["tonk", "space", "home", "note"],
            vec!["tonk", "retract", "note", "id:note"],
            vec!["tonk", "blob", "add", "note.txt"],
            vec!["tonk", "import", "data.csv"],
        ] {
            let mut invocation = args.clone();
            invocation.extend(["--dry-run", "--no-sync", "--quiet"]);
            assert!(
                Cli::try_parse_from(&invocation).is_ok(),
                "shared write switches rejected for {args:?}"
            );
        }
    }

    #[test]
    fn macro_writes_expose_notation_and_eval_uses_json_directly() {
        for args in [
            &[
                "tonk",
                "concept",
                "add",
                "note",
                "--field",
                "title:text:one",
                "--notation",
            ][..],
            &[
                "tonk",
                "view",
                "add",
                "note",
                "--template",
                "[:p ?title]",
                "--notation",
            ],
            &["tonk", "space", "home", "note", "--notation"],
            &["tonk", "retract", "note", "id:note", "--notation"],
        ] {
            assert!(
                Cli::try_parse_from(args).is_ok(),
                "new spelling rejected: {args:?}"
            );
        }
        assert!(Cli::try_parse_from(["tonk", "eval", "-c", "note:", "--json"]).is_ok());
        assert!(
            Cli::try_parse_from(["tonk", "concept", "add", "note", "--attr", "title:text:one"])
                .is_err()
        );
        assert!(Cli::try_parse_from(["tonk", "eval", "-c", "note:", "--format", "json"]).is_err());
    }

    #[test]
    fn nouns_list_bare_and_space_owns_home_and_agents() {
        for args in [
            &["tonk", "space"][..],
            &["tonk", "remote"],
            &["tonk", "concept"],
            &["tonk", "view"],
            &["tonk", "blob"],
            &["tonk", "space", "home", "note"],
            &["tonk", "space", "agents"],
        ] {
            assert!(
                Cli::try_parse_from(args).is_ok(),
                "bare noun rejected: {args:?}"
            );
        }
        for args in [
            &["tonk", "space", "list"][..],
            &["tonk", "remote", "list"],
            &["tonk", "concept", "ls"],
            &["tonk", "view", "ls"],
            &["tonk", "blob", "ls"],
            &["tonk", "account", "space", "list"],
            &["tonk", "account", "spaces"],
            &["tonk", "home", "note"],
            &["tonk", "agents"],
            &["tonk", "space", "use"],
        ] {
            assert!(
                Cli::try_parse_from(args).is_err(),
                "retired spelling parsed: {args:?}"
            );
        }
    }

    #[test]
    fn status_and_show_replace_context_schema_and_entity_query() {
        for args in [
            &["tonk", "show"][..],
            &["tonk", "show", "--all"],
            &["tonk", "show", "--notation"],
            &["tonk", "show", "task"],
            &["tonk", "show", "task", "id:one"],
            &["tonk", "show", "task", "--json"],
            &["tonk", "show", "task", "--notation"],
        ] {
            assert!(
                Cli::try_parse_from(args).is_ok(),
                "show form rejected: {args:?}"
            );
        }
        for args in [
            &["tonk", "context"][..],
            &["tonk", "schema"],
            &["tonk", "query", "task", "id:one"],
            &["tonk", "show", "task", "--all"],
            &["tonk", "show", "--json", "--all"],
            &["tonk", "show", "--notation", "--all"],
        ] {
            assert!(
                Cli::try_parse_from(args).is_err(),
                "retired form parsed: {args:?}"
            );
        }
        assert_eq!(STATUS_SCHEMA_VERSION, "tonk.status.v3");
    }

    #[test]
    fn index_and_parser_command_sets_cannot_drift() {
        let mut indexed: Vec<_> = CLI_INDEX
            .lines()
            .filter_map(|line| line.strip_prefix("   "))
            .filter_map(|line| line.split_whitespace().next())
            .collect();
        indexed.sort_unstable();
        let command = Cli::command();
        let mut visible: Vec<_> = command
            .get_subcommands()
            .filter(|command| !command.is_hide_set())
            .map(clap::Command::get_name)
            .collect();
        visible.sort_unstable();
        assert_eq!(indexed, visible);

        for name in indexed {
            if let Err(error) = Cli::try_parse_from(["tonk", name]) {
                assert_ne!(
                    error.kind(),
                    clap::error::ErrorKind::InvalidSubcommand,
                    "index command does not parse: {name}"
                );
            }
        }
    }

    #[test]
    fn every_listed_guide_has_a_description_and_body() {
        for topic in guide::TOPICS {
            assert!(
                guide::description(topic).is_some(),
                "missing description: {topic}"
            );
            assert!(guide::topic(topic).is_some(), "missing body: {topic}");
        }
    }

    #[test]
    fn guides_do_not_teach_retired_cli_spellings() {
        for retired in [
            "tonk connect",
            "tonk context",
            "tonk guide",
            "tonk schema",
            "tonk home",
            "tonk agents",
            "tonk space list",
            "tonk remote list",
            "tonk concept ls",
            "tonk view ls",
            "tonk blob ls",
            "tonk account space list",
            "tonk account spaces",
            "--attr",
            "--format",
        ] {
            // Matched at a word boundary rather than as a bare
            // substring: `--attr` is a prefix of the live
            // `--attribute`, and a plain `contains` flagged the guide
            // for teaching the CURRENT spelling.
            let flagged = guide::GUIDE.match_indices(retired).any(|(at, _)| {
                guide::GUIDE[at + retired.len()..]
                    .chars()
                    .next()
                    .is_none_or(|next| !next.is_alphanumeric() && next != '-' && next != '_')
            });
            assert!(!flagged, "guide still teaches retired spelling `{retired}`");
        }
    }

    #[test]
    fn representative_guide_commands_parse() {
        for args in [
            &[
                "tonk",
                "concept",
                "add",
                "note",
                "--field",
                "title:text:one",
            ][..],
            &["tonk", "assert", "note", "--title", "hello"],
            &["tonk", "query", "note", "--json"],
            &["tonk", "retract", "note", "id:note"],
            &["tonk", "view", "add", "note", "--template", "[:p ?title]"],
            &["tonk", "space", "home", "note"],
            &["tonk", "space", "new", "scratch", "--site", "./scratch"],
            &["tonk", "space", "use", "scratch"],
            &["tonk", "space", "unbind"],
            &["tonk", "render", "alice@person!label"],
            &[
                "tonk",
                "remote",
                "add",
                "prod",
                "https://access.example.com",
            ],
            &["tonk", "remote", "set-upstream", "prod"],
            &[
                "tonk",
                "join",
                "https://example/#tonk-agent-v1=invite",
                "--name",
                "shared",
            ],
            &["tonk", "help", "views"],
            &["tonk", "status", "--json"],
        ] {
            assert!(
                Cli::try_parse_from(args).is_ok(),
                "guide command no longer parses: {args:?}"
            );
        }
    }

    /// The commands the README quick start and the no-account recovery
    /// messages send people to.
    #[dialog_common::test]
    fn it_parses_the_commands_docs_and_recovery_messages_name() {
        for args in [
            &["tonk", "show"][..],
            &["tonk", "concept"],
            &["tonk", "view"],
            &["tonk", "help", "-g"],
            &["tonk", "help", "notation"],
            &["tonk", "join", "https://tonk.example/space/x#y"],
            &["tonk", "space", "link", "garden"],
        ] {
            assert!(
                Cli::try_parse_from(args).is_ok(),
                "advertised command no longer parses: {args:?}"
            );
        }
        for retired in [
            &["tonk", "schema"][..],
            &["tonk", "guide"],
            &["tonk", "concept", "ls"],
            &["tonk", "view", "ls"],
            &["tonk", "account", "login"],
        ] {
            assert!(
                Cli::try_parse_from(retired).is_err(),
                "retired command parses again; restore it in the docs: {retired:?}"
            );
        }
    }

    #[test]
    fn view_kind_and_home_flags_parse() {
        for (value, expected) in [
            ("detail", ViewKindArg::Detail),
            ("directory", ViewKindArg::Directory),
            ("label", ViewKindArg::Label),
            ("title", ViewKindArg::Title),
        ] {
            let cli = Cli::try_parse_from([
                "tonk",
                "view",
                "add",
                "note",
                "--kind",
                value,
                "--template",
                "[:p ?title]",
                "--home",
            ])
            .expect("view kind parses");
            let Some(Command::View {
                command: Some(ViewCommand::Add { kind, home, .. }),
                ..
            }) = cli.command
            else {
                panic!("expected view add command");
            };
            assert_eq!(kind, expected);
            assert!(home);
        }

        let cli = Cli::try_parse_from(["tonk", "view", "add", "note", "--template", "[:p ?title]"])
            .expect("default view kind parses");
        assert!(matches!(
            cli.command,
            Some(Command::View {
                command: Some(ViewCommand::Add {
                    kind: ViewKindArg::Detail,
                    home: false,
                    ..
                }),
                ..
            })
        ));
        assert!(
            Cli::try_parse_from([
                "tonk",
                "view",
                "add",
                "note",
                "--kind",
                "gallery",
                "--template",
                "[:p ?title]",
            ])
            .is_err()
        );
    }

    #[test]
    fn view_add_rejects_the_removed_name_and_anchor_spellings() {
        assert!(
            Cli::try_parse_from([
                "tonk",
                "view",
                "add",
                "note",
                "--anchor",
                "note-card",
                "--template",
                "[:p ?title]",
            ])
            .is_err(),
            "a view has no entity of its own to anchor"
        );

        assert!(
            Cli::try_parse_from([
                "tonk",
                "view",
                "add",
                "note",
                "--name",
                "note-card",
                "--template",
                "[:p ?title]",
            ])
            .is_err(),
            "the removed view-specific --name spelling must be rejected"
        );

        assert!(
            Cli::try_parse_from([
                "tonk",
                "join",
                "https://example/#tonk-agent-v1=invite",
                "--name",
                "shared"
            ])
            .is_ok(),
            "unrelated --name flags remain available"
        );
    }

    #[test]
    fn eval_home_flag_parses() {
        let cli = Cli::try_parse_from(["tonk", "eval", "app.notation", "--home", "todo"]).unwrap();
        let Some(Command::Eval(EvalArgs { home, .. })) = cli.command else {
            panic!("expected eval command");
        };
        assert_eq!(home.as_deref(), Some("todo"));
    }

    #[test]
    fn reading_the_agents_claim_is_a_subcommand_that_owns_its_json_flag() {
        // `--json` used to sit on the parent, where `tonk space agents --json set
        // AGENTS.md` parsed fine and then had to be refused at runtime. On
        // `get` the combination cannot be spelled.
        assert!(matches!(
            Cli::try_parse_from(["tonk", "space", "agents", "get", "--json"])
                .unwrap()
                .command,
            Some(Command::Space {
                command: Some(SpaceCommand::Agents {
                    command: Some(AgentsCommand::Get { json: true })
                }),
                ..
            })
        ));

        // Bare `tonk space agents` still projects the Markdown.
        assert!(matches!(
            Cli::try_parse_from(["tonk", "space", "agents"])
                .unwrap()
                .command,
            Some(Command::Space {
                command: Some(SpaceCommand::Agents { command: None }),
                ..
            })
        ));

        assert!(Cli::try_parse_from(["tonk", "agents"]).is_err());
    }

    #[test]
    fn space_rm_no_longer_accepts_the_flag_that_did_nothing() {
        // `--delete` was hidden and inert: deleting the data is the default,
        // so a script still passing it was passing a flag with no effect.
        assert!(Cli::try_parse_from(["tonk", "space", "rm", "garden", "--delete"]).is_err());

        let cli = Cli::try_parse_from(["tonk", "space", "rm", "garden", "--keep-data"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Space {
                command: Some(SpaceCommand::Rm {
                    keep_data: true,
                    yes: false,
                    ..
                }),
                ..
            })
        ));
    }

    #[test]
    fn binding_a_directory_is_a_space_subcommand_with_no_top_level_alias() {
        // `use` and `unbind` are inverses, so they live in the same group.
        // The top-level spelling is gone rather than aliased: an alias would
        // leave half the pair where it was, which is what the move fixes.
        let cli = Cli::try_parse_from(["tonk", "space", "use", "garden"]).unwrap();
        let Some(Command::Space {
            command: Some(SpaceCommand::Use { name }),
            ..
        }) = cli.command
        else {
            panic!("expected space use");
        };
        assert_eq!(name, "garden");

        assert!(Cli::try_parse_from(["tonk", "space", "use"]).is_err());

        assert!(Cli::try_parse_from(["tonk", "use", "garden"]).is_err());
    }
}
