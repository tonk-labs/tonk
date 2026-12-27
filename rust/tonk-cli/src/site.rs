//! Site open and init.
//!
//! A *site* is a directory that contains a single dialog
//! repository named `main`. Commands use its active branch, defaulting
//! to `main` until the replica switches. A site's directory is never
//! located by walking the current directory: the caller resolves
//! it through the space registry (see [`crate::space`]) and passes
//! the path in directly.
//!
//! [`TonkSite`] is the assembled context every command works
//! against: profile, operator (rooted at the site directory), the
//! repository, and the active branch.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::LazyLock;

use anyhow::{Context, Result, bail};
use dialog_capability::{Subject, did};
use dialog_credentials::key::ExtractableKey;
use dialog_credentials::{Ed25519Signer, Extractable};
use dialog_effects::storage::{self as storage_fx, Directory, Location, LocationExt as _};
use dialog_peer::{Peer, Session};
use dialog_reactor::{BranchSession, Reactor, ReactorError, RepositoryState};
use dialog_repository::{Repository, RepositoryExt as _, RepositoryMemoryExt as _};
use dialog_storage::provider::storage::{NativeSpace, Storage};
use dialog_ucan::UcanDelegation;
use dialog_ucan_core::DelegationChain;
use dialog_ucan_core::time::Timestamp;
use dialog_ucan_core::time::timestamp::{Duration, SystemTime};
use dialog_varsig::{Did, Principal};
use tonk_account::prefix::{
    SPACE_ROOT_SITE_PREFIX, space_root_site, validate_prefix as verify_prefix,
};

/// The standard-library notation document seeded into a freshly
/// created repository: the built-in concepts, views, commands, and
/// rules. Embedded at compile time (`include_str!`, not a runtime
/// file read) so it travels with the binary and with test archives.
/// This is the same `core.yaml` the worker fetches and lowers at
/// repository creation.
const STANDARD_LIBRARY: &str = include_str!("../../tonk-core/assets/library/core.yaml");

/// Whether the seeded standard library declares a concept (or a
/// command, its transient sibling) called `name`.
///
/// Live schema enumeration also sees these runtime concepts, and on a
/// fresh space they outnumber the author's own by forty to one.
/// Agent-facing listings use this to keep the application vocabulary
/// short — see [`crate::schema::is_system_concept`].
///
/// Only `concept!:` and `command!:` anchors count. The library also
/// anchors attributes, views, and routes, but those live in a
/// different namespace: a concept named after one of them is the
/// author's, not the library's.
pub(crate) fn standard_library_declares_concept(name: &str) -> bool {
    STANDARD_LIBRARY_CONCEPTS.contains(name)
}

/// Every concept and command anchor the library declares, scanned
/// once. See [`STANDARD_LIBRARY_PINS`] for why these are sets and not
/// a scan per lookup.
static STANDARD_LIBRARY_CONCEPTS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    STANDARD_LIBRARY
        .lines()
        .filter_map(declared_concept)
        .collect()
});

/// The concept (or command) anchor declared on one standard-library
/// line. `None` for every other line.
fn declared_concept(line: &str) -> Option<&str> {
    let anchor = line
        .strip_prefix("concept!: &")
        .or_else(|| line.strip_prefix("command!: &"))?;
    anchor
        .split_ascii_whitespace()
        .next()
        .map(|anchor| anchor.trim_end_matches(':'))
}

/// Whether the seeded standard library pins `uri` as the `this:` of
/// one of its own declarations.
///
/// Every library declaration that matters here — its views above all —
/// carries an explicit `this:`, so the set of pinned URIs is exactly
/// the set of entities the library seeded. Listings of branch data
/// (`tonk view`) use it to tell the library's twenty-five views
/// from the author's own.
///
/// Query variables (`this: ?this`, inside the library's rules) are not
/// entities and never match a claim's subject, so they are skipped.
pub(crate) fn standard_library_pins_entity(uri: &str) -> bool {
    STANDARD_LIBRARY_PINS.contains(uri)
}

/// Every entity the library pins, scanned once.
///
/// The listing that calls this asks per claim row and per renderable
/// attribute, so a scan per lookup would walk the whole embedded
/// document a few thousand times to list a handful of views.
static STANDARD_LIBRARY_PINS: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| STANDARD_LIBRARY.lines().filter_map(pinned_entity).collect());

/// The `this:` value declared on one standard-library line, at any
/// indentation. `None` for every other line, and for the query
/// variables the library's rule bodies bind.
fn pinned_entity(line: &str) -> Option<&str> {
    let value = line.trim_start().strip_prefix("this:")?.trim();
    (!value.is_empty() && !value.starts_with('?')).then_some(value)
}

/// Name of the dialog repository tonk uses inside `.tonk/`.
pub const REPO_NAME: &str = "main";

/// Default branch before the replica selects another one.
pub const BRANCH_NAME: &str = "main";

/// Profile name used for the local identity.
pub const PROFILE_NAME: &str = "tonk";

/// Operator derivation context — distinguishes the tonk-derived
/// operator key from operator keys derived by other tools sharing
/// the same profile (e.g. the worker). The literal stays `"slide"`
/// for backward compatibility: it salts the operator key, so
/// changing it would re-derive a new DID and lock every existing
/// repo out of its delegations.
const OPERATOR_CONTEXT: &[u8] = b"slide";

/// Name of the `.tonk/` sub-directory holding repository data.
pub const SITE_DIRNAME: &str = ".tonk";

/// Whether `root` already holds site data.
///
/// The dialog repository always lands in `<root>/<REPO_NAME>/`, so
/// that directory is the marker regardless of how the site was
/// created. Callers use it to tell "creating a site here" from
/// "adopting the site already here" — a distinction
/// [`TonkSite::init_at_with`] deliberately erases by being
/// idempotent.
///
/// A bare `root` that exists but holds no repository reads as no
/// data: an empty directory is not a site.
pub fn has_site_data(root: &Path) -> bool {
    root.join(REPO_NAME).is_dir()
        || root.join(crate::connections::MARKER_FILE).exists()
        || root.join(crate::connections::DATA_MARKER_FILE).exists()
        || root
            .join("data")
            .join(crate::connections::DATA_MARKER_FILE)
            .exists()
}

/// An opened tonk site: profile, operator, repository, and a
/// reactor, all wired up against the on-disk `.tonk/` directory.
///
/// Branch access goes through the [`Reactor`] rather than a raw
/// `Branch` handle, so tonk shares the worker's reactive layer:
/// the first [`Self::branch`] acquire opens and caches the branch
/// (with its warm content-addressed node cache), and later
/// acquires reuse it. Tonk opens no subscriptions, so the
/// reactor's broadcast machinery is dormant; it is used purely
/// for the cached handle and the uniform query/commit surface.
pub struct TonkSite {
    /// Absolute path to the `.tonk/` directory backing this site.
    pub root: PathBuf,
    /// The user's profile (shared identity).
    pub profile: Peer<NativeSpace>,
    /// Operator rooted at [`Self::root`].
    pub operator: crate::account_authority::AccountBoundOperator,
    /// The `main` repository handle. Verifier-typed (`Credential`):
    /// commits flow through the operator's authority chain, so the
    /// repo handle itself doesn't need to carry a signer.
    pub repository: Repository,
    /// Reactive layer over the repository's branches. Owns the
    /// cached branch handles tonk reads and writes through.
    pub reactor: Reactor,
    /// Exact profile-local account and space registry used to open this site.
    pub account_store: crate::space::SpaceStore,
}

impl TonkSite {
    /// Wait for `branch`'s turn to write on this replica (see
    /// [`crate::queue`]). Take it before reading the head a write builds
    /// on, and keep it until the write has published.
    pub async fn turn(&self, branch: &str) -> std::io::Result<crate::queue::Turn> {
        crate::queue::take(&self.root, branch).await
    }

    /// Wait for the active branch's turn to write (see [`Self::turn`]).
    pub async fn active_turn(&self) -> Result<crate::queue::Turn> {
        let name = crate::branches::active_name(self).await?;
        self.turn(&name)
            .await
            .with_context(|| format!("failed to wait for branch '{name}' to be free"))
    }

    /// Whether this site uses isolated invitation authority instead of an account.
    pub fn is_scoped(&self) -> bool {
        self.operator.is_scoped()
    }

    /// Open an already-existing site at the given directory.
    /// Errors if the directory exists but the dialog repository
    /// inside it is missing or unreadable.
    pub async fn open(root: &Path) -> Result<Self> {
        Self::open_with(root, default_config()?).await
    }

    /// [`Self::open`] with caller-supplied [`SiteConfig`] —
    /// lets tests redirect the profile directory and pick a
    /// unique profile name without touching the user's real
    /// data dir.
    pub async fn open_with(root: &Path, config: SiteConfig) -> Result<Self> {
        crate::connections::reject_generic_open(root)?;
        let root = root
            .canonicalize()
            .with_context(|| format!("could not canonicalize {}", root.display()))?;
        let (profile, operator) = build_profile_and_operator(&root, &config).await?;

        // Ask the data itself before anything opens a branch — opening it is
        // what fails on old data, and it fails deep enough to be unreadable.
        //
        // Reading it by path is the weak part, and deliberate for now.
        // `BranchReference::cell` addresses the same record without knowing
        // the layout, but `Cell<T>` carries a CBOR codec: `Cell<Vec<u8>>`
        // tries to decode the record *into* a byte string and fails, since
        // it is a map. Getting the bytes undecoded needs a codec-free read
        // dialog does not expose — which is what dialog-db#449 asks for.
        //
        // Branches migrate independently, so this asks about the one every
        // command below opens and says nothing about any other.
        let revision =
            std::fs::read(root.join(tonk_account::revision_path(REPO_NAME, BRANCH_NAME))).ok();
        match tonk_account::readability(revision.as_deref()) {
            tonk_account::Readability::Current => {}
            tonk_account::Readability::Legacy => {
                bail!("{}", tonk_account::LEGACY_FORMAT_REMEDY)
            }
            tonk_account::Readability::Unknown => {
                // Not a revision this build understands, and not recognisably
                // an old one either. Fall through: the branch open below
                // reports whatever is actually wrong, which beats guessing
                // migration.
            }
        }

        let repository = load_repository(&profile, &operator, &root)
            .await
            .with_context(|| {
                format!(
                    "failed to load repository '{REPO_NAME}' at {}",
                    root.display()
                )
            })?;

        let reactor = reactor_for(&profile, &repository);
        let operator = crate::account_authority::wrap(
            operator,
            profile.clone(),
            config.account_store.clone(),
            config.require_account,
        )
        .await?;

        Ok(Self {
            root,
            profile,
            operator,
            repository,
            reactor,
            account_store: config.account_store,
        })
    }

    /// [`Self::init`] with caller-supplied [`SiteConfig`].
    ///
    /// Historical parent-relative form: the site lands at
    /// `parent/.tonk/`. Kept for the test fixtures that model the
    /// pre-registry layout; new callers go through
    /// [`Self::init_at_with`].
    pub async fn init_with(parent: &Path, config: SiteConfig) -> Result<Self> {
        let parent = parent
            .canonicalize()
            .with_context(|| format!("could not canonicalize {}", parent.display()))?;
        Self::init_at_with(&parent.join(SITE_DIRNAME), config).await
    }

    /// Initialize (or adopt) a site whose directory is exactly
    /// `root` — no `.tonk/` nesting. This is what canonical space
    /// storage uses: the registry maps a space name to this
    /// directory. Idempotent: an existing repository at `root` is
    /// loaded, not clobbered, which is also how `tonk space new
    /// --site <path>` adopts pre-existing storage.
    pub async fn init_at_with(root: &Path, config: SiteConfig) -> Result<Self> {
        crate::connections::reject_generic_open(root)?;
        std::fs::create_dir_all(root)
            .with_context(|| format!("failed to create {}", root.display()))?;
        // Record the format beside the data, so the next incompatible change
        // is detected by reading a number rather than by matching the text of
        // a decode failure.
        std::fs::write(
            root.join(tonk_account::SITE_FORMAT_FILE),
            serde_json::to_vec_pretty(&tonk_account::SiteFormat::current())?,
        )
        .with_context(|| format!("failed to stamp the site format at {}", root.display()))?;
        let root = root
            .canonicalize()
            .with_context(|| format!("could not canonicalize {}", root.display()))?;

        let (profile, operator) = build_profile_and_operator(&root, &config).await?;

        // Try to load first. If absent, create + persist a
        // repo→profile delegation chain so the profile can later
        // mint further delegations (invites, etc.) over this
        // repo. Without that root chain `profile.access().claim`
        // fails with "no delegation chain found" the moment we
        // try to mint an invite.
        let (repository, fresh) = match load_repository(&profile, &operator, &root).await {
            Ok(repository) => (repository, false),
            Err(_) => (
                bootstrap_repository(&profile, &operator, &config, &root)
                    .await
                    .with_context(|| format!("failed to bootstrap repository '{REPO_NAME}'"))?,
                true,
            ),
        };

        let reactor = reactor_for(&profile, &repository);
        let operator = crate::account_authority::wrap(
            operator,
            profile.clone(),
            config.account_store.clone(),
            config.require_account,
        )
        .await?;

        let site = Self {
            root,
            profile,
            operator,
            repository,
            reactor,
            account_store: config.account_store,
        };

        // Seed the standard library into a freshly-created repo, the
        // same way the worker does at repository creation (it fetches
        // and lowers `/library/core.yaml`). Without this, a tonk-only
        // repo lacks the built-in concepts (`tonk:view`, etc.) that
        // `tonk render` / `<tonk-display>` resolve against.
        if fresh {
            site.seed_standard_library().await?;
        }

        Ok(site)
    }

    /// Lower the standard library (`tonk-core/assets/library/core.yaml`)
    /// into the main branch via the evaluate pipeline, committing the
    /// built-in concepts/views/rules in one pass.
    async fn seed_standard_library(&self) -> Result<()> {
        crate::eval::run_against_site(
            self,
            crate::eval::Source::Library(STANDARD_LIBRARY.to_string()),
            crate::eval::Options::default(),
        )
        .await
        .map(|_| ())
        .map_err(|e| anyhow::anyhow!("failed to seed standard library: {e}"))
    }

    /// Acquire a named branch on this site's repository.
    ///
    /// Branches hold separate data and are migrated separately, so anything
    /// walking a whole space names each in turn rather than assuming `main`.
    /// Hold the session while using its cached branch handle.
    pub async fn named_branch(&self, branch: &str) -> Result<BranchSession, ReactorError> {
        self.reactor
            .repository(REPO_NAME)
            .branch(branch)
            .acquire(&self.operator)
            .await
    }

    /// Acquire the site's active branch, naming the remedy when the data
    /// predates this build's format.
    ///
    /// The first acquisition in a process also moves what an earlier
    /// release stored to the shape this one reads and writes
    /// ([`BranchReference::migrate_once`]): the storage rewrite under the
    /// number band, definitions recorded the earlier way, and rules stored
    /// under an identity an earlier dialog release gave them, which would
    /// otherwise be inert. The move is announced on stderr before it runs
    /// and summed up after; a failed one is reported and the command
    /// proceeds on what the earlier release left.
    ///
    /// [`BranchReference::migrate_once`]: dialog_reactor::BranchReference::migrate_once
    pub async fn branch(&self) -> Result<BranchSession, ReactorError> {
        let name = crate::branches::active_name(self).await.map_err(|error| {
            ReactorError::BranchNotFound {
                repo: REPO_NAME.to_owned(),
                branch: "active".to_owned(),
                reason: error.to_string(),
            }
        })?;
        let branch = self.reactor.repository(REPO_NAME).branch(&name);
        let session = branch.acquire(&self.operator).await.map_err(|error| {
            let text = error.to_string();
            if tonk_account::is_legacy_format(&text) {
                // `reason` carries the remedy, so it travels with the
                // existing variant rather than needing a new one here.
                return ReactorError::BranchNotFound {
                    repo: REPO_NAME.to_owned(),
                    branch: name.clone(),
                    reason: tonk_account::LEGACY_FORMAT_REMEDY.to_owned(),
                };
            }
            error
        })?;
        if branch
            .migration_pending(&self.operator)
            .await
            .unwrap_or(false)
        {
            eprintln!("note: moving this space to this release's storage format…");
        }
        match branch.migrate_once(&self.operator).await {
            Ok(Some(upgraded)) => {
                if upgraded.storage.is_some() {
                    eprintln!("note: rewrote the space's storage under one number band");
                }
                if !upgraded.definitions.is_empty() {
                    eprintln!(
                        "note: moved {} definition(s) to their current identity",
                        upgraded.definitions.moves.len() + upgraded.definitions.rewritten.len()
                    );
                }
                if !upgraded.rules.reinstalled.is_empty() {
                    eprintln!(
                        "note: re-installed {} rule(s) under their current identity",
                        upgraded.rules.reinstalled.len()
                    );
                }
                for (rule, reasons) in &upgraded.rules.unmapped {
                    eprintln!(
                        "warning: rule {rule} answers nothing until it is written again: {reasons:?}"
                    );
                }
                for rule in &upgraded.rules.undecodable {
                    eprintln!("warning: rule {rule} does not read and answers nothing");
                }
                if !upgraded.rules.rewritten.is_empty() {
                    eprintln!(
                        "note: rewrote {} rule body(ies) in the current format",
                        upgraded.rules.rewritten.len()
                    );
                }
            }
            Ok(None) => {}
            Err(error) => eprintln!("warning: upgrade failed: {error}"),
        }
        Ok(session)
    }
}

/// Every DID a roster row for this installation could be keyed on, most
/// specific first.
///
/// Three identities can name one installation and they are not
/// interchangeable:
///
/// - the **account** signed in here, which a linked device writes rows under;
/// - the durable **local root** this device delegates from once a passkey
///   account is linked. Living in the profile rather than the registry, it
///   survives sign-out;
/// - the **onboarding account** — the durable root before any passkey, what
///   unlinked creates delegate to and unlinked joins stamp their membership
///   with. Read from its grant's issuer, so rows it wrote stay recognizable
///   even after sign-in retires the account itself;
/// - the **profile**, this device's own key, as the last resort.
///
/// Reading and writing resolve through this same order, so a row this
/// installation writes is a row it later recognizes as its own.
///
/// Matches the worker's `member_did`, so a founder row written here and one
/// written by the browser converge to the same content-derived entity across
/// every device on the same account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    account: Option<String>,
    local_root: Option<String>,
    onboarding: Option<String>,
    profile: String,
}

impl Identity {
    /// Resolve this installation's identities from one open replica.
    ///
    /// The account comes from one recovered canonical session snapshot.
    /// A signed-out installation may retain its durable local root. Both
    /// are installation properties, so any replica answers for them.
    pub async fn of(site: &TonkSite) -> Result<Self> {
        if site.is_scoped() {
            return Ok(Self {
                account: None,
                local_root: None,
                onboarding: None,
                profile: site.profile.did().to_string(),
            });
        }
        let active = crate::account_session::snapshot(
            &site.profile,
            site.operator.local(),
            &site.account_store,
        )
        .await?
        .active;
        let account = active.as_ref().map(|account| account.root_did.clone());
        let local_root = match active {
            Some(active) => Some(active.root_did),
            None => crate::identity::local_root_for_store(
                &site.profile,
                site.operator.local(),
                &site.account_store,
            )
            .await?
            .map(|root| root.root_did),
        };
        Ok(Self {
            account,
            local_root,
            onboarding: onboarding_grant_issuer(site).await,
            profile: site.profile.did().to_string(),
        })
    }

    /// The root of the account signed in here, if any.
    ///
    /// Narrower than [`Self::dids`] on purpose. "Which account am I signed
    /// in as" is a question about canonical session state, which
    /// changes when somebody switches accounts; "can this installation act
    /// on this space" is the broader question the other identities answer.
    pub fn account(&self) -> Option<&str> {
        self.account.as_deref()
    }

    /// The identities in the order a roster row is looked for.
    pub fn dids(&self) -> impl Iterator<Item = &str> {
        self.account
            .as_deref()
            .into_iter()
            .chain(self.local_root.as_deref())
            .chain(self.onboarding.as_deref())
            .chain(std::iter::once(self.profile.as_str()))
    }

    /// Installation identities that do not depend on the ambient cached
    /// account. Browser-selected local-space linking uses this narrower set
    /// so an unrelated legacy CLI account cannot affect eligibility.
    pub fn local_dids(&self) -> impl Iterator<Item = &str> {
        self.local_root
            .as_deref()
            .into_iter()
            .chain(self.onboarding.as_deref())
            .chain(std::iter::once(self.profile.as_str()))
    }

    /// The DID this installation writes a roster row under: the most
    /// specific identity it has.
    pub fn member_did(&self) -> Result<Did> {
        let did = self.dids().next().expect("the profile is always present");
        did.parse()
            .with_context(|| format!("'{did}' is not a valid DID"))
    }
}

/// The DID a roster row for this installation is keyed on.
///
/// See [`Identity`] for why there are three candidates and why this is the
/// order they are tried in.
pub async fn member_did(site: &TonkSite) -> Result<Did> {
    Identity::of(site).await?.member_did()
}

/// The onboarding account's DID, read from its persisted grant's
/// issuer. Best effort, and deliberately independent of the custodian:
/// rows the onboarding account wrote must stay recognizable after
/// sign-in retires it.
async fn onboarding_grant_issuer(site: &TonkSite) -> Option<String> {
    let bytes = site
        .profile
        .secrets()
        .site(crate::onboarding::ONBOARDING_GRANT_SITE)
        .load::<Vec<u8>>()
        .perform(&site.profile)
        .await
        .ok()?;
    let chain = DelegationChain::try_from(bytes.as_slice()).ok()?;
    Some(chain.issuer().to_string())
}

/// Stamp this installation as the space's founder.
///
/// Account-owned creation and `tonk space link` each call this once. The
/// content-derived membership entity makes retries idempotent.
pub async fn record_founder_membership(site: &TonkSite) -> Result<()> {
    let member = member_did(site).await?;
    record_founder_membership_for(site, member).await
}

/// Stamp an explicit member DID as founder.
///
/// The roster lives on the content branch, because only upstreamed branches
/// sync: a roster written to the local-only meta branch never reaches the
/// account's other devices or the people it is shared with. The write goes
/// through the reactor's cached `main` handle for the same reason the worker's
/// does — a commit through a separate handle leaves the cached one pinned at
/// its old head and wedges later sync.
pub async fn record_founder_membership_for(site: &TonkSite, member: Did) -> Result<()> {
    use tonk_schema::{MemberRole, Membership};

    let membership = Membership::new(member, site.repository.did());
    let _turn = site.active_turn().await?;
    let session = site
        .branch()
        .await
        .context("failed to open the membership branch")?;
    session
        .handle()
        .transact(|transaction| {
            std::future::ready(Ok::<_, dialog_repository::CommitError>(
                transaction
                    .assert(membership.clone())
                    .assert(MemberRole::founder(membership.this().clone())),
            ))
        })
        .perform(&site.operator)
        .await
        .context("failed to record founder membership")?;
    Ok(())
}

/// Create the repository, mint a self → profile delegation, and
/// persist it so the profile holds the root of a chain it can
/// extend. This mirrors the worker's `create_repository`
/// startup; without it, tonk can write to the repo through the
/// operator's blanket `Subject::any()` delegation but can't
/// delegate to anyone *else* (which is what `tonk invite`
/// needs).
///
/// Returns the verifier-only `Repository<Credential>` form
/// because the rest of tonk treats every repo handle uniformly,
/// regardless of how it was bootstrapped.
async fn bootstrap_repository(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    config: &SiteConfig,
    root: &Path,
) -> Result<Repository> {
    let account_store = &config.account_store;
    let require_account = config.require_account;
    let provision_account_spaces = config.provision_account_spaces;
    let local_root =
        crate::identity::local_root_for_store(profile, operator, account_store).await?;
    let account_operator = if require_account {
        crate::account::require_account_with_operator_in(profile, operator, account_store).await?;
        let account_operator =
            crate::account_state::credential_operator_for_store(profile, account_store).await?;
        Some(account_operator)
    } else {
        None
    };
    // The durable owner: the passkey root once one is linked, else this
    // device's onboarding account — a real account custodied locally,
    // minted on first use, the same shape the worker gives a browser
    // from first boot. Unlinked spaces then have the same anatomy as
    // linked ones, and `tonk account login` moves them with the shared
    // account rotation instead of adopting a bespoke local form.
    let store_operator =
        crate::account_state::store_operator_with_config(profile, account_store).await?;
    let onboarding = match &local_root {
        Some(_) => None,
        None => Some(crate::onboarding::account(profile, &store_operator).await?),
    };
    let durable_did: dialog_varsig::Did = match (&local_root, &onboarding) {
        (Some(record), _) => record
            .root_did
            .parse()
            .context("stored root DID is invalid")?,
        (None, Some(secret)) => {
            use dialog_varsig::Principal as _;
            // The grant travels by exact bytes so every operator store
            // holds the same delegation; this site's operator installs
            // it here, where the space chain will be proven.
            crate::onboarding::install_grant(profile, operator)
                .await?
                .context("the onboarding account has no device grant")?;
            secret
                .signer()
                .await
                .map_err(|error| anyhow::anyhow!("the onboarding signer did not derive: {error}"))?
                .did()
        }
        (None, None) => unreachable!("an onboarding account is minted when no root exists"),
    };

    // Creating the space takes its key into the account's custody, sealed
    // to the account before the space exists, with a copy for this profile:
    // the copy the account's other devices recover the space from.
    let seed = zeroize::Zeroizing::new(rand::random::<[u8; 32]>());
    let signer = <Ed25519Signer<Extractable> as ExtractableKey>::import(&*seed)
        .await
        .context("failed to derive the space signer")?;

    let signer_repo = profile
        .space(REPO_NAME)
        .create()
        .with_credential(signer)
        .perform(operator)
        .await
        .context("failed to create repository")?;
    let delegation = signer_repo
        .access()
        .claim(&signer_repo)
        .delegate(durable_did.clone())
        .perform(operator)
        .await
        .context("failed to mint repo→profile delegation")?;
    let prefix = delegation.into_chain();
    let prefix_bytes = prefix
        .to_bytes()
        .context("failed to serialize repo→root delegation")?;
    profile
        .secrets()
        .site(space_root_site(&signer_repo.did(), &durable_did))
        .save(prefix_bytes)
        .perform(profile)
        .await
        .context("failed to persist repo→root delegation")?;

    profile
        .access()
        .save(UcanDelegation(prefix.clone()))
        .perform(operator)
        .await
        .context("failed to persist repo→profile delegation")?;

    if require_account {
        let account_operator = account_operator
            .as_ref()
            .expect("account operator exists when an account is required");
        if crate::account_state::open_account_branch_in(profile, account_operator, account_store)
            .await?
            .is_none()
        {
            bail!("the account repository is not ready to retain this space");
        }
        crate::account_state::retain_space_delegation_in(
            profile,
            account_operator,
            account_store,
            &prefix,
        )
        .await?;
        if provision_account_spaces {
            crate::customer::provision_in(profile, account_store, &signer_repo.did(), &prefix)
                .await
                .context("failed to provision the account-owned space")?;
        }
    }

    load_repository(profile, operator, root)
        .await
        .context("failed to reload repository after bootstrap")
}

/// Mount an exact delegated repository subject at a fresh site directory
/// without writing membership, role, name, invitation, or provenance facts.
pub async fn mount_delegated_at(
    root: &Path,
    chain: DelegationChain,
    config: SiteConfig,
) -> Result<TonkSite> {
    if root.exists() {
        anyhow::bail!("a site already exists at {}", root.display());
    }
    std::fs::create_dir_all(root)
        .with_context(|| format!("failed to create {}", root.display()))?;
    mount_delegated_in_empty(root, chain, config).await
}

/// Mount into an empty directory already owned by a caller-side staging guard.
///
/// Unlike [`mount_delegated_at`], this internal adapter accepts the directory's
/// existence but still refuses to adopt or overwrite any content in it.
pub(crate) async fn mount_delegated_in_empty(
    root: &Path,
    chain: DelegationChain,
    config: SiteConfig,
) -> Result<TonkSite> {
    let metadata = std::fs::symlink_metadata(root)
        .with_context(|| format!("failed to inspect staged site {}", root.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        anyhow::bail!("staged site is not a real directory: {}", root.display());
    }
    if std::fs::read_dir(root)
        .with_context(|| format!("failed to read staged site {}", root.display()))?
        .next()
        .transpose()?
        .is_some()
    {
        anyhow::bail!("staged site is not empty: {}", root.display());
    }
    let root = root
        .canonicalize()
        .with_context(|| format!("could not canonicalize {}", root.display()))?;
    let (profile, operator) = build_profile_and_operator(&root, &config).await?;
    mount_delegated_inner(&root, profile, operator, chain, config, true).await
}

/// Mount with profile/operator state already prepared by the invite parser.
///
/// An invite supplies its own authority, so this path does not impose the
/// account precondition used when restoring an account-root prefix. Before an
/// account is linked, a valid profile-ending prefix remains reusable on this
/// device and can be connected to an account by the later profile union.
pub(crate) async fn mount_delegated_with(
    root: &Path,
    profile: Peer<NativeSpace>,
    operator: Peer<NativeSpace, Session>,
    chain: DelegationChain,
    config: SiteConfig,
) -> Result<TonkSite> {
    mount_delegated_inner(root, profile, operator, chain, config, false).await
}

async fn mount_delegated_inner(
    root: &Path,
    profile: Peer<NativeSpace>,
    operator: Peer<NativeSpace, Session>,
    chain: DelegationChain,
    config: SiteConfig,
    require_reusable: bool,
) -> Result<TonkSite> {
    let local_root =
        crate::identity::local_root_for_store(&profile, &operator, &config.account_store).await?;
    let require_account = config.require_account && require_reusable;
    if require_account {
        crate::account::require_account_with_operator_in(
            &profile,
            &operator,
            &config.account_store,
        )
        .await?;
    }
    let authority_root: Did = match local_root {
        Some(root) => root
            .root_did
            .parse()
            .context("stored root DID is invalid")?,
        None => {
            // Before a passkey exists the device's durable root is its
            // onboarding account, and a reusable prefix may terminate
            // there — sign-in rotation re-roots it later.
            let store_operator =
                crate::account_state::store_operator_with_config(&profile, &config.account_store)
                    .await?;
            match crate::onboarding::did(&profile, &store_operator).await? {
                Some(did) => did,
                None if require_reusable => {
                    bail!("neither a root nor an onboarding account exists on this device")
                }
                None => profile.did(),
            }
        }
    };
    let subject = chain
        .subject()
        .cloned()
        .context("delegated authority has no repository subject")?;
    let chain_bytes = chain
        .to_bytes()
        .context("failed to serialize delegated authority")?;
    let reusable = verify_prefix(&chain_bytes, &authority_root).await;
    if require_reusable && let Err(error) = &reusable {
        anyhow::bail!("delegated prefix is not reusable account-root authority: {error}");
    }

    profile
        .access()
        .save(UcanDelegation(chain))
        .perform(&operator)
        .await
        .context("failed to persist delegated authority")?;
    let reusable = if matches!(
        &reusable,
        Err(tonk_account::prefix::PrefixError::AccountRootIntermediate)
    ) {
        // A handoff back to the issuing browser account includes that root
        // before its final hop. Retain the already-signed prefix ending at
        // the first root, rather than treating the whole loop as a reusable
        // prefix. Recovery proves stored authority; it never mints a new hop.
        let recovered = recover_prefix(&profile, &operator, &subject, &authority_root)
            .await?
            .context("claimed authority has no reusable account-root prefix")?;
        verify_prefix(&recovered.to_bytes()?, &authority_root).await
    } else {
        reusable
    };
    if let Ok(validated) = reusable {
        let prefix_bytes = validated
            .chain
            .to_bytes()
            .context("failed to serialize delegated prefix")?;
        profile
            .secrets()
            .site(space_root_site(&subject, &authority_root))
            .save(prefix_bytes)
            .perform(&profile)
            .await
            .context("failed to persist delegated account-root prefix")?;
    }

    tonk_account::peer::mount_verifier(
        profile.storage(),
        site_location(root, REPO_NAME)?,
        &subject,
    )
    .await
    .context("failed to provision delegated repository")?;

    let repository = load_repository(&profile, &operator, root)
        .await
        .context("failed to load delegated repository")?;
    let reactor = reactor_for(&profile, &repository);
    let operator = crate::account_authority::wrap(
        operator,
        profile.clone(),
        config.account_store.clone(),
        require_account,
    )
    .await?;
    Ok(TonkSite {
        root: root.to_path_buf(),
        profile,
        operator,
        repository,
        reactor,
        account_store: config.account_store,
    })
}

/// Load the exact reusable prefix for a site, recovering it from pre-feature
/// profile authority when the dedicated credential is absent.
pub async fn account_root_prefix(site: &TonkSite, account_root: &Did) -> Result<DelegationChain> {
    match adopt_account_root_prefix_for(
        &site.profile,
        site.operator.local(),
        &site.repository.did(),
        account_root,
    )
    .await
    {
        Ok(chain) => {
            site.profile
                .access()
                .save(UcanDelegation(chain.clone()))
                .perform(site.operator.local())
                .await
                .context("failed to retain account-root authority for this profile")?;
            Ok(chain)
        }
        Err(profile_error) if site.profile.holds_key(&site.repository.did()).await? => {
            direct_account_root_prefix(site, account_root)
                .await
                .with_context(|| {
                    format!(
                        "the peer cannot delegate this space and no direct delegation from it was found: {profile_error}"
                    )
                })
        }
        Err(error) => Err(error),
    }
}

/// Take the repository of the site at `root` into the account's custody
/// when its space still holds the signing key a release before keys left
/// the storage kept there: part of upgrading the site as it opens. The key
/// leaves the space only into the credential store beside it, the one way
/// a key leaves a space. A peer with no account yet leaves the key where it
/// is, for an open once it has one.
async fn adopt_legacy_space(profile: &Peer<NativeSpace>, root: &Path) -> Result<()> {
    if profile.authority().await.is_err() {
        return Ok(());
    }
    let location = site_location(root, REPO_NAME)?;
    let adopted = dialog_storage::provider::storage::CredentialStore::<NativeSpace>::new()
        .adopt_from(profile.storage(), &location)
        .await;
    let signer = match adopted {
        Ok(dialog_credentials::Credential::Signer(signer)) => signer,
        Ok(dialog_credentials::Credential::Verifier(_))
        | Err(storage_fx::StorageError::NotFound(_)) => {
            return Ok(());
        }
        Err(error) => return Err(error).context("failed to adopt the space's stored key"),
    };
    let dialog_credentials::Signer::Ed25519(key) = signer.signer().clone();
    // Natively every export of a key is its seed.
    let dialog_credentials::KeyExport::Extractable(seed) = key
        .export()
        .await
        .map_err(|error| anyhow::anyhow!("failed to export the space's key: {error:?}"))?;
    let seed: [u8; 32] = seed
        .as_slice()
        .try_into()
        .context("the space's stored key is not a key")?;
    let key = <Ed25519Signer<Extractable> as ExtractableKey>::import(&seed)
        .await
        .map_err(|error| anyhow::anyhow!("failed to import the space's key: {error:?}"))?;
    profile
        .adopt_space(key)
        .await
        .context("failed to take the space into the account's custody")
}

/// Persist the direct `space -> account-root` prefix the space's custody
/// left: creating, adopting or handing a space over has it delegate to the
/// account it is held for. Provisioning consumes the first proof as the
/// space's consent, so an otherwise valid chain through an onboarding
/// account is intentionally not sufficient here. Found, never minted: one
/// that is missing is custody that never reached the account, reported as
/// such.
pub async fn direct_account_root_prefix(
    site: &TonkSite,
    account_root: &Did,
) -> Result<DelegationChain> {
    let subject = site.repository.did();
    let chain = recover_prefix(&site.profile, site.operator.local(), &subject, account_root)
        .await?
        .with_context(|| {
            format!(
                "no delegation from {subject} reaches {account_root}: the space's custody never reached that account"
            )
        })?;
    anyhow::ensure!(
        chain.issuer() == &subject && chain.proofs().count() == 1,
        "no direct delegation from {subject} to {account_root}: the space's custody never reached that account"
    );
    let bytes = chain
        .to_bytes()
        .context("failed to serialize the account-root prefix")?;
    let validated = validate_prefix(bytes.clone(), account_root)
        .await
        .context("the account-root prefix is invalid")?;
    site.profile
        .access()
        .save(UcanDelegation(validated.clone()))
        .perform(site.operator.local())
        .await
        .context("failed to retain the space's authority for this peer")?;
    save_prefix(
        &site.profile,
        site.operator.local(),
        &space_root_site(&site.repository.did(), account_root),
        bytes,
    )
    .await
    .context("failed to persist the account-root prefix")?;
    Ok(validated)
}

/// Decode a stored prefix for `account_root`.
async fn validate_prefix(bytes: Vec<u8>, account_root: &Did) -> Result<DelegationChain> {
    Ok(verify_prefix(&bytes, account_root).await?.chain)
}

/// Read one credential site, treating absence and emptiness alike.
async fn optional_credential(
    profile: &Peer<NativeSpace>,
    _operator: &Peer<NativeSpace, Session>,
    site: String,
) -> Result<Option<Vec<u8>>> {
    match profile
        .secrets()
        .site(site)
        .load::<Vec<u8>>()
        .perform(profile)
        .await
    {
        Ok(bytes) if bytes.is_empty() => Ok(None),
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if crate::account_state::credential_is_missing(&error) => Ok(None),
        Err(error) => Err(error).context("failed to load a stored authority prefix"),
    }
}

/// Resolve the reusable `subject → … → account_root` prefix, recovering it
/// from retained delegations when no validated credential is stored yet.
///
/// Every path that authorizes a remote request for a space needs this exact
/// prefix, so all of them recover the same way. Authority claimed before the
/// account existed stops at the profile until linking retains the profile →
/// account union. Recovery composes that existing path without minting a new
/// ownership edge; explicit ownership adoption remains a separate operation.
pub async fn load_account_root_prefix_for(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    subject: &Did,
    account_root: &Did,
) -> Result<DelegationChain> {
    let current = space_root_site(subject, account_root);
    if let Some(bytes) = optional_credential(profile, operator, current.clone()).await? {
        return validate_prefix(bytes, account_root)
            .await
            .context("stored account-root prefix is invalid");
    }

    // A v1 credential is copied only when its signatures and terminal root
    // validate for the explicitly requested account.
    let legacy = format!("{SPACE_ROOT_SITE_PREFIX}{subject}");
    if let Some(bytes) = optional_credential(profile, operator, legacy).await?
        && let Ok(chain) = validate_prefix(bytes.clone(), account_root).await
    {
        save_prefix(profile, operator, &current, bytes)
            .await
            .context("failed to migrate the account-root prefix")?;
        return Ok(chain);
    }

    let chain = recover_prefix(profile, operator, subject, account_root)
        .await?
        .context("no existing authority reaches this account root")?;
    let bytes = chain
        .to_bytes()
        .context("failed to serialize the account-root prefix")?;
    let validated = validate_prefix(bytes.clone(), account_root)
        .await
        .context("recovered account-root prefix is invalid")?;
    save_prefix(profile, operator, &current, bytes)
        .await
        .context("failed to persist the account-root prefix")?;
    Ok(validated)
}

/// Explicitly adopt authority held by `profile` into `account_root`.
///
/// This is the only boundary allowed to mint a new space-to-account prefix;
/// routine remote authorization calls [`load_account_root_prefix_for`] and
/// therefore cannot silently change ownership.
pub async fn adopt_account_root_prefix_for(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    subject: &Did,
    account_root: &Did,
) -> Result<DelegationChain> {
    match load_account_root_prefix_for(profile, operator, subject, account_root).await {
        Ok(chain) => Ok(chain),
        Err(_) => {
            let chain = mint_prefix(profile, operator, subject, account_root).await?;
            let bytes = chain
                .to_bytes()
                .context("failed to serialize adopted account-root prefix")?;
            let validated = validate_prefix(bytes.clone(), account_root)
                .await
                .context("adopted account-root prefix is invalid")?;
            save_prefix(
                profile,
                operator,
                &space_root_site(subject, account_root),
                bytes,
            )
            .await
            .context("failed to persist adopted account-root prefix")?;
            Ok(validated)
        }
    }
}

/// Compatibility name for callers that explicitly establish ownership.
pub async fn account_root_prefix_for(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    subject: &Did,
    account_root: &Did,
) -> Result<DelegationChain> {
    adopt_account_root_prefix_for(profile, operator, subject, account_root).await
}

async fn save_prefix(
    profile: &Peer<NativeSpace>,
    _operator: &Peer<NativeSpace, Session>,
    site: &str,
    bytes: Vec<u8>,
) -> Result<()> {
    profile
        .secrets()
        .site(site.to_string())
        .save(bytes)
        .perform(profile)
        .await?;
    Ok(())
}

/// Rebuild the prefix from delegations the profile's access branch retains.
///
/// Ask the branch prover for the account root directly. Proving as the
/// profile would stop at the shorter `subject → … → profile` path and omit
/// the union edge needed by account-bound authorization.
pub(crate) async fn recover_prefix(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    subject: &Did,
    account_root: &Did,
) -> Result<Option<DelegationChain>> {
    let access = Repository::from(profile.did())
        .branch(dialog_repository::ACCESS_BRANCH)
        .open()
        .perform(operator)
        .await
        .context("failed to open the profile access branch")?;
    let proof = match access
        .delegations()
        .prove(
            account_root.clone(),
            dialog_ucan::Scope {
                subject: dialog_ucan_core::subject::Subject::Specific(subject.clone()),
                command: dialog_ucan_core::command::Command::parse("/use")
                    .expect("the use command is valid"),
                parameters: dialog_ucan::Parameters::default(),
            },
        )
        .perform(operator)
        .await
    {
        Ok(proof) => proof,
        Err(dialog_capability::access::AuthorizeError::UnprovenSubject { .. }) => return Ok(None),
        Err(error) => return Err(error).context("failed to recover repository authority"),
    };
    let delegations = proof
        .proofs
        .into_iter()
        .map(|certificate| certificate.0)
        .collect::<Vec<_>>();
    if delegations.is_empty() {
        return Ok(None);
    }
    DelegationChain::try_from(delegations)
        .context("recovered repository authority is not a valid chain")
        .map(Some)
}

/// Extend held authority over `subject` to the account root.
async fn mint_prefix(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    subject: &Did,
    account_root: &Did,
) -> Result<DelegationChain> {
    let delegation: UcanDelegation = profile
        .access()
        .claim(Subject::from(subject.clone()))
        .delegate(account_root.clone())
        .perform(operator)
        .await
        .context("this profile cannot delegate the space to the account root")?;
    Ok(delegation.into_chain())
}

/// Knobs for [`TonkSite::open_with`] / [`TonkSite::init_with`].
/// The defaults (via [`default_config`]) reproduce what `tonk`
/// does on a real install: profile named `tonk` in the platform
/// profile directory.
#[derive(Debug, Clone)]
pub struct SiteConfig {
    /// Profile name tonk opens (or creates).
    pub profile_name: String,
    /// Where the profile directory lives. `Directory::Profile`
    /// is the platform default; tests pick `Directory::At(...)`
    /// to redirect onto a temp dir.
    pub profile_directory: Directory,
    /// Whether minting durable authority must have an account behind it.
    /// Production enables this; legacy-isolation test fixtures disable it,
    /// and get a software-generated root instead (see
    /// [`build_profile_and_operator`]).
    pub require_account: bool,
    /// Whether fresh account-owned repositories call `/provider/add`.
    /// Production account profiles enable this; authority-only fixtures may
    /// disable it while still exercising account-bound authorization.
    pub provision_account_spaces: bool,
    /// Profile-scoped account repository and session state.
    pub account_store: crate::space::SpaceStore,
}

impl SiteConfig {
    /// Builder shortcut: same as [`default_config`] but with the
    /// profile name overridden. Lets tests namespace their
    /// profile so parallel runs don't collide.
    pub fn with_profile_name(name: impl Into<String>) -> Result<Self> {
        Ok(Self {
            profile_name: name.into(),
            profile_directory: Directory::Profile,
            require_account: false,
            provision_account_spaces: false,
            account_store: crate::space::SpaceStore::open()
                .context("failed to locate account state")?,
        })
    }
}

/// The site config tonk uses out of the box — profile named
/// [`PROFILE_NAME`] in the platform profile directory. Exposed
/// so the binary and other crate modules can pass it to
/// `*_with` constructors without reaching into `dialog-effects`
/// for [`Directory::Profile`].
pub fn default_config() -> Result<SiteConfig> {
    Ok(SiteConfig {
        profile_name: PROFILE_NAME.to_string(),
        profile_directory: Directory::Profile,
        require_account: crate::invocation::var_os("TONK_UNSAFE_ALLOW_DEVICE_ROOT").is_none(),
        provision_account_spaces: true,
        account_store: crate::space::SpaceStore::open()
            .context("failed to locate account state")?,
    })
}

/// Open (or create) the shared profile and build a tonk
/// operator rooted at the site directory for repository data.
/// Identity lives at `config.profile_directory`; only the
/// dialog-repo blocks live under the site directory.
///
/// Exposed as `pub(crate)` so the [`crate::invite`] module can
/// reuse the same wiring when claiming an invite into a fresh
/// site (the join path provisions the space from a verifier
/// credential rather than via `profile.repository(...).open()`,
/// but the profile + operator setup is the same).
async fn derive_operator_for_profile(
    root: &Path,
    profile: &Peer<NativeSpace>,
) -> Result<Peer<NativeSpace, Session>> {
    let root_str = root
        .to_str()
        .with_context(|| format!("non-UTF-8 path: {}", root.display()))?
        .to_owned();
    let expiration = Timestamp::new(
        SystemTime::now() + Duration::from_secs(tonk_identity::session::SESSION_TTL_SECONDS),
    )
    .context("native session expiration is out of range")?;
    // The signing session is held in memory for this process only. Every
    // CLI invocation opens a site afresh, so a durable grant here would
    // commit one more certificate to the profile per `tonk pull`.
    let operator = profile
        .session(OPERATOR_CONTEXT)
        .space(profile.state())
        .base(Directory::At(root_str))
        .grant(profile.access().claim(Subject::any()).expires(expiration))
        .await
        .context("failed to build operator")?;
    Ok(operator)
}

/// Load the repository of the site at `root`, from where it is stored.
///
/// Every site's space is named [`REPO_NAME`], and a peer resolves a space
/// name from the records it keeps before its base directory, so the name
/// would find whichever site recorded it last. A site's repository is
/// loaded from its own directory instead, and upgraded and opened as
/// loading it by name would.
pub(crate) async fn load_repository(
    profile: &Peer<NativeSpace>,
    operator: &Peer<NativeSpace, Session>,
    root: &Path,
) -> Result<Repository> {
    adopt_legacy_space(profile, root).await?;
    let credential = Subject::from(did!("local:storage"))
        .attenuate(storage_fx::Storage)
        .attenuate(site_location(root, REPO_NAME)?)
        .load()
        .perform(profile.storage())
        .await?;
    let repository = Repository::from(credential);
    repository.upgrade().perform(operator).await?;
    repository
        .subject()
        .registry()
        .open()
        .perform(operator)
        .await?;
    Ok(repository)
}

/// A reactor over `profile` whose site repository is `repository`, the one
/// [`load_repository`] loaded, rather than the space its name resolves to.
pub(crate) fn reactor_for(profile: &Peer<NativeSpace>, repository: &Repository) -> Reactor {
    let reactor = Reactor::new(profile.credential().clone());
    reactor.repos().write().insert(
        REPO_NAME.to_owned(),
        Arc::new(RepositoryState::new(Arc::new(Repository::from(
            repository.credential().clone(),
        )))),
    );
    reactor
}

/// Where the space `name` of the site at `root` is stored: the directory
/// the site's operator resolves space names against.
pub(crate) fn site_location(root: &Path, name: &str) -> Result<Location> {
    let root = root
        .to_str()
        .with_context(|| format!("non-UTF-8 path: {}", root.display()))?;
    Ok(Location::new(Directory::At(root.to_owned()), name))
}

/// Open the peer the profile `name` in `directory` is: its key from the
/// credential store the system tonk runs as keeps there, its spaces in the
/// storage that system owns, granted to it, and onboarded.
///
/// With `create` false, a profile that holds no key yet is refused rather
/// than given a fresh one.
pub async fn open_profile(
    name: impl AsRef<str>,
    directory: Directory,
    create: bool,
) -> Result<Peer<NativeSpace>> {
    let name = name.as_ref();
    let (credentials, system) = tonk_account::peer::open_system::<NativeSpace>(directory.clone())
        .await
        .context("failed to open the system key")?;
    let storage = Storage::<NativeSpace>::default().owned_by(system.did());
    let location = Location::new(directory.clone(), name);
    let profile = tonk_account::peer::open_peer(
        location.clone(),
        directory,
        storage,
        &credentials,
        &system,
        create,
        &dialog_reactor::ProfileUpgrade,
    )
    .await
    .with_context(|| format!("failed to open profile '{name}'"))?;
    tonk_account::peer::migrate_site_secrets(&profile, &location, &legacy_sites())
        .await
        .with_context(|| format!("failed to move the site secrets of profile '{name}'"))?;
    Ok(profile)
}

/// Every site secret the CLI kept in a profile's space before site
/// secrets were sealed to its peer's vault.
fn legacy_sites() -> Vec<String> {
    [
        crate::identity::LOCAL_ROOT_SITE,
        crate::account::ACCOUNT_LINK_SITE,
        tonk_account::TRUSTED_BASE_CREDENTIAL_SITE,
        tonk_account::CUSTOMER_CREDENTIAL_SITE,
        tonk_account::PENDING_WORK_CREDENTIAL_SITE,
        crate::onboarding::ONBOARDING_ENVELOPE_SITE,
        crate::onboarding::ONBOARDING_GRANT_SITE,
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

/// Outcome of [`transplant_at_with`].
pub struct Transplanted {
    /// The reopened site, now under the fresh subject.
    pub site: TonkSite,
    /// The subject the history was adopted from.
    pub origin: String,
}

/// Re-root the site at `root` under a freshly minted subject, keeping
/// every block, branch cell, and the whole history in place.
///
/// A space's identity is its self-asserted `credential/key/self`, so
/// the re-root archives that file under the origin's own DID and runs
/// the same bootstrap a fresh creation runs — seed sealed to the
/// account, repo → root delegation minted and retained — over the
/// store that already holds the data. History is not rewritten: the
/// first commit under the new subject opens a new origin whose parent
/// is the old head, and it records the [`tonk_schema::Transplant`]
/// scar plus a restamped repository name, so the seam stays queryable.
///
/// Everything minted for the origin subject dies with it — delegations,
/// outstanding invites, provisioning. The caller re-wires sync and
/// hands out fresh invites.
pub async fn transplant_at_with(
    root: &Path,
    name: &str,
    config: SiteConfig,
) -> Result<Transplanted> {
    use tonk_schema::prelude::DidExt as _;
    use tonk_schema::{RepositoryName, Transplant};

    crate::connections::reject_generic_open(root)?;
    let root = root
        .canonicalize()
        .with_context(|| format!("could not canonicalize {}", root.display()))?;

    // Collect what the scar records through a normal open, so the data
    // proves readable before anything is touched.
    let (origin, tree) = {
        let site = TonkSite::open_with(&root, config.clone()).await?;
        let session = site
            .branch()
            .await
            .context("failed to open the main branch")?;
        let revision = session
            .handle()
            .revision()
            .context("the space has no head revision to transplant")?;
        (site.repository.did(), revision.tree.to_string())
    };
    // The raw head record, byte-exact — the same layout-level read
    // `open_with` performs, and for the same reason (dialog-db#449).
    let head = std::fs::read(root.join(tonk_account::revision_path(REPO_NAME, BRANCH_NAME)))
        .context("failed to read the head revision record")?;

    // The credential slot IS the identity, so the rename is the
    // re-root. Archived under the origin's DID it stays as provenance,
    // and keeps the origin signer around when the transplant was
    // voluntary rather than forced by lost keys.
    let keys = root.join(REPO_NAME).join("credential").join("key");
    std::fs::rename(keys.join("self"), keys.join(origin.to_string()))
        .context("failed to archive the origin credential")?;

    let minted = mint_fresh_subject(&root, &config).await;
    if minted.is_err() && !keys.join("self").exists() {
        // A site with no self credential at all is strictly worse than
        // the origin-keyed one this started from, so put it back. When
        // the bootstrap died after writing the new credential, the slot
        // is occupied and the retry archives it like any origin.
        let _ = std::fs::rename(keys.join(origin.to_string()), keys.join("self"));
    }
    minted?;

    let site = TonkSite::open_with(&root, config).await?;
    let _turn = site.active_turn().await?;
    let session = site
        .branch()
        .await
        .context("failed to reopen the main branch")?;
    let transplant = Transplant::new(&origin, head, tree);
    session
        .handle()
        .transact(|transaction| {
            std::future::ready(Ok::<_, dialog_repository::CommitError>(
                transaction
                    .assert(RepositoryName {
                        this: site.repository.did().this(),
                        name: tonk_schema::domain::repo::Name(name.to_owned()),
                    })
                    .assert(transplant.clone()),
            ))
        })
        .perform(&site.operator)
        .await
        .context("failed to record the transplant")?;

    Ok(Transplanted {
        site,
        origin: origin.to_string(),
    })
}

/// The identity-minting half of a transplant: the same bootstrap a
/// fresh creation runs, over a store that already holds the data.
async fn mint_fresh_subject(root: &Path, config: &SiteConfig) -> Result<()> {
    let (profile, operator) = build_profile_and_operator(root, config).await?;
    bootstrap_repository(&profile, &operator, config, root).await?;
    Ok(())
}

pub(crate) async fn build_profile_and_operator(
    root: &Path,
    config: &SiteConfig,
) -> Result<(Peer<NativeSpace>, Peer<NativeSpace, Session>)> {
    let profile =
        open_profile(&config.profile_name, config.profile_directory.clone(), true).await?;
    let operator = derive_operator_for_profile(root, &profile).await?;

    Ok((profile, operator))
}
