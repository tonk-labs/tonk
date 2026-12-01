//! Per-concept attribute types in the `xyz.tonk.*` sub-domains.
//!
//! Each concept owns its own attribute namespace
//! (`xyz.tonk.replica`, `xyz.tonk.branch`, `xyz.tonk.remote`) so
//! its descriptor never matches entities of another shape — a
//! `Branch:` query would otherwise return [`Remote`] entities
//! since both have a `name` and an `origin` claim under the
//! shared `xyz.tonk` namespace.
//!
//! [`TrackingBranch`] reuses the `xyz.tonk.branch` namespace
//! because a tracking branch *is* a local branch with one extra
//! relation; its entities should still surface in a `branch:`
//! query.
//!
//! [`Remote`]: crate::Remote
//! [`TrackingBranch`]: crate::TrackingBranch

// The `#[derive(Attribute)]` macro generates helper types and
// associated functions without doc comments. Suppress the
// crate-level `missing_docs` lint for this module so the macros
// compile under `-D warnings`.
#![allow(missing_docs)]

use dialog_corpus::Entity;
use dialog_query::Attribute;
use dialog_repository::SiteAddress;

/// Attributes that live on [`Replica`] entities only.
///
/// [`Replica`]: crate::Replica
pub mod replica {
    use super::{Attribute, Entity};

    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.replica")]
    pub struct Name(pub String);

    /// The repository this replica is a view of. Tonk's own spelling:
    /// `dialog.replica/*` is dialog's, surfaced by dialog for the branch
    /// being queried and reserved against anyone else writing it, so a
    /// replica tonk records has to be named in tonk's namespace. The
    /// entity is dialog's derivation, so the two describe one thing.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.replica")]
    pub struct Subject(pub Entity);

    /// The peer holding the replica.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.replica")]
    pub struct Profile(pub Entity);

    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.replica")]
    pub struct Kind(pub Entity);

    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.replica")]
    pub struct Status(pub Entity);

    /// The branch this replica is currently on.
    ///
    /// Dialog models where each branch IS —
    /// [`dialog.branch/revision`] — but nothing models which one you
    /// are looking at, so this is tonk's. Named `active` after
    /// Mercurial's active bookmark rather than git's `HEAD`, which
    /// means two things and would collide with the revision above.
    ///
    /// Cardinality-one is the point: a second assert supersedes, so
    /// "one active branch" is a property of the data rather than an
    /// invariant something has to maintain. The account facts it
    /// replaces had no such guarantee, and a query for them answered
    /// with every account the device had ever linked.
    ///
    /// The `tonk.dialog.*` namespace says this extends dialog's model
    /// and is tonk's only until dialog adopts it; migrating is a
    /// rename with the entity and value unchanged.
    ///
    /// [`dialog.branch/revision`]: https://github.com/dialog-db/dialog-db
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("tonk.dialog.replica")]
    #[pick(last)]
    pub struct ActiveBranch(pub Entity);
}

/// Attributes tonk adds to dialog's peer model.
///
/// A peer and a profile are one entity in two roles:
/// `dialog.replica/peer` names the peer holding a replica — this
/// device in the local role, the serving service in the remote one.
/// So an address is an attribute on that entity, not a concept of its
/// own: there is no peer to identify separately from the profile.
pub mod peer {
    use super::{Attribute, SiteAddress};

    /// Serialized [`SiteAddress`] bytes — the opaque payload used to
    /// locate a peer.
    ///
    /// Zero or more: a peer may be reachable several ways, including
    /// locally (`idb:` in a browser, `file:///` natively), so "here"
    /// is not the one peer that has to be a special case.
    ///
    /// Keyed on the peer, and a profile's branch bookkeeping all lives
    /// on one `meta` branch, so a peer's address is ONE fact there
    /// however many repositories it serves — a changed address is a
    /// single update. The same encoding as `xyz.tonk.remote/address`,
    /// which this supersedes: that one hangs the address off a
    /// `Remote` entity standing between a branch and the peer holding
    /// it, and so restates it once per repository served.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("tonk.dialog.peer")]
    pub struct Address(pub Vec<u8>);

    impl Address {
        /// Encode a [`SiteAddress`] as dag-cbor bytes.
        pub fn encode(address: &SiteAddress) -> Self {
            let bytes = serde_ipld_dagcbor::to_vec(address)
                .expect("SiteAddress is serde-serializable and dag-cbor-compatible");
            Self(bytes)
        }

        /// Decode the stored dag-cbor bytes back into a
        /// [`SiteAddress`].
        pub fn decode(
            &self,
        ) -> Result<SiteAddress, serde_ipld_dagcbor::DecodeError<std::convert::Infallible>>
        {
            serde_ipld_dagcbor::from_slice(&self.0)
        }
    }
}

/// Attributes tonk adds to dialog's branch model.
pub mod tonk_branch {
    use super::{Attribute, Entity};

    /// The branch this one follows.
    ///
    /// One attribute, entity to entity. Both ends are ordinary branches
    /// on ordinary replicas — the difference is only which peer holds
    /// them — so there is no separate "remote branch" to model and no
    /// remote to indirect through.
    ///
    /// Dialog holds the same relationship in a CELL (its `Upstream`
    /// enum: a remote name, a branch name and the tree at the last sync
    /// point), so there is no `dialog.*` vocabulary to reuse; this is
    /// that relationship as a fact a rule can traverse.
    ///
    /// Everything else about the upstream is a traversal rather than a
    /// field that could disagree with it:
    ///
    /// ```text
    /// upstream -> branch/replica -> replica/subject   which repository
    ///                            -> replica/profile   which peer
    /// ```
    ///
    /// Absence is meaningful: a branch with no upstream follows
    /// nothing, which on the profile repository is what signed out
    /// means.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("tonk.dialog.branch")]
    #[pick(last)]
    pub struct Upstream(pub Entity);
}

/// Attributes for the account-level space directory — one entry per
/// space, shared by every device on the account.
///
/// Distinct from the `xyz.tonk.replica` namespace on purpose: replica
/// rows are per-device (their entity hashes the device profile in),
/// and now that profile main syncs through the account every device's
/// rows land everywhere. A directory that queried replica attributes
/// would list one row per device per space. These attributes hang on
/// the repository's own entity instead, so all devices converge on
/// one entry.
pub mod space {
    use super::{Attribute, Entity};

    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.space")]
    pub struct Subject(pub Entity);

    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.space")]
    pub struct Status(pub Entity);

    /// Whether this device holds a local replica of the space. Written
    /// to the profile-main OVERLAY only — device-local, never
    /// replicated — so the Hub can style a directory row it cannot
    /// open locally (the hollow, replicate-on-first-visit space).
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.space")]
    #[pick(last)]
    pub struct Local(pub bool);

    /// Whether a replication for this space is in flight on this device.
    /// Overlay-only, like [`Local`]: the fact's PRESENCE is the state,
    /// so it is retracted when the pull settles rather than set false,
    /// and a worker that dies mid-pull leaves nothing to clear.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.space")]
    #[pick(last)]
    pub struct Replicating(pub bool);

    /// The account providing this space with the access service. Its
    /// PRESENCE is the record that the space is provisioned; the sync
    /// engine retracts it when the service answers that the subject is
    /// no longer served, returning the row to local-only. The value is
    /// the providing account's DID entity — stable across replicas, so
    /// every device asserts the identical fact and the record converges
    /// (a timestamp here would give each writer its own value).
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.space")]
    #[pick(last)]
    pub struct Provider(pub Entity);

    /// The space's display name, mirrored into the account directory
    /// (the content-branch copy stays the editable source of truth) so
    /// every device can label a space it has not replicated yet.
    /// Written at create and updated by the rename command.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.space")]
    pub struct Name(pub String);

    /// The optional short description mirrored into the account directory.
    /// The repository-authored `xyz.tonk.repo/description` remains the source
    /// of truth; this copy lets the Hub render without mounting every space.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.space")]
    pub struct Description(pub String);

    /// When this space was founded, unix seconds.
    ///
    /// Written once at creation and never updated, so it records the
    /// founding rather than the most recent mount. A space that arrived
    /// by invite has none: joining is not founding, and the absence is
    /// what distinguishes the two.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.space")]
    #[pick(last)]
    pub struct FoundedAt(pub u64);

    /// The sync endpoint this space is served from — the UCAN address
    /// `main`'s upstream syncs through. The queryable twin of the
    /// `home.address` the space's grants carry in their signed meta,
    /// which rides inside the delegation envelope and cannot be
    /// queried. Absent for a local-only space.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.space")]
    #[pick(last)]
    pub struct HomeAddress(pub String);

    /// The profile that founded the space.
    ///
    /// The account is already implied — the directory belongs to it —
    /// so this records WHICH DEVICE created the space, which is
    /// otherwise lost: the ownership delegation's audience is the
    /// account, and the founding device leaves no other trace.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.space")]
    #[pick(last)]
    pub struct FoundedBy(pub Entity);

    /// The SF Symbol name this account shows for the space in the desktop
    /// sidebar. A personal label on the account directory, so it follows
    /// the account to every device; the desktop writes it.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.space")]
    #[pick(last)]
    pub struct Icon(pub String);

    /// The named color token tinting the space's sidebar icon, alongside
    /// [`Icon`].
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.space")]
    #[pick(last)]
    pub struct Color(pub String);
}

/// Attributes of `tonk:model-choice`: the desktop chat provider and model
/// the account chose, on the account's root DID. Keys, executable paths and
/// base URLs stay on each Mac.
pub mod model_choice {
    use super::Attribute;

    /// The desktop's provider token, such as `claude` or `anthropic`.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.model-choice")]
    #[pick(last)]
    pub struct Provider(pub String);

    /// The provider's model ID; absent means its default.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.model-choice")]
    #[pick(last)]
    pub struct Model(pub String);
}

/// Attributes describing a device authorization — an
/// `account -> profile` powerline as a device list presents it.
///
/// These hang off the DELEGATION's own entity (its blob hash), not a
/// separate record: the delegation IS the authorization, so a parallel
/// row could disagree with the proof it describes. Dialog already
/// decomposes issuer/audience/subject/expiration onto that entity;
/// these are the fields it does not carry.
///
/// Namespaced `xyz.tonk.device` rather than `xyz.tonk.authorization`,
/// which already means an invite's access proof. One namespace holding
/// both would make "authorization" ambiguous between a device link and
/// a share link.
/// Attributes of a passkey that can recover an account, keyed on the
/// custody DID its PRF output derives.
pub mod recovery {
    use super::Attribute;

    /// The credential id the authenticator returns, at creation and on
    /// every assertion. What an assertion names to select this credential.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.recovery")]
    #[pick(last)]
    pub struct CredentialId(pub String);

    /// Unix seconds at credential creation — when Tonk ran the ceremony,
    /// not anything the authenticator signs.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.recovery")]
    #[pick(last)]
    pub struct CreatedAt(pub u64);

    /// The browser and operating system where creation ran, e.g. `Chrome
    /// on macOS`. Never the password manager or storage provider —
    /// WebAuthn does not expose those reliably.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.recovery")]
    #[pick(last)]
    pub struct CreatedOn(pub String);

    /// The WebAuthn `user.name` this credential was created with — what a
    /// passkey manager lists the entry under.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.recovery")]
    #[pick(last)]
    pub struct Name(pub String);

    /// The WebAuthn `user.displayName`.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.recovery")]
    #[pick(last)]
    pub struct DisplayName(pub String);
}

/// Attributes of an account's recovery phrase, keyed on the custody DID
/// the phrase derives. A namespace of its own so a phrase never reads as
/// a passkey: the passkey list requires `xyz.tonk.recovery` attributes a
/// phrase does not have.
pub mod recovery_phrase {
    use super::Attribute;

    /// When the phrase was set up, unix seconds.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.recovery.phrase")]
    #[pick(last)]
    pub struct CreatedAt(pub u64);
}

pub mod device {
    use super::{Attribute, Entity};

    /// When the device was linked, unix seconds.
    ///
    /// Distinct from the delegation's `notBefore`: that bounds validity,
    /// this records the act. A re-issued link with the same validity
    /// window still gets a new creation time.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.device")]
    #[pick(last)]
    pub struct CreatedAt(pub u64);

    /// Human label for the device, e.g. "Chrome on macOS".
    ///
    /// The same string the account ceremony sends onward as
    /// `deviceName`, kept here so a device list renders offline instead
    /// of requiring a round trip to the account service.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.device")]
    #[pick(last)]
    pub struct Title(pub String);

    /// Why the delegation exists, e.g. `case:device-link`.
    ///
    /// An entity label rather than text, so a typo cannot silently read
    /// as a different reason.
    ///
    /// Duplicated from the delegation's signed `meta` because `meta` is
    /// NOT decomposed into facts — it rides inside the envelope and
    /// cannot be queried. The signed copy stays authoritative; this one
    /// exists so a list can filter without opening envelopes.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.device")]
    #[pick(last)]
    pub struct Reason(pub Entity);
}

/// Attributes for the `tonk/sync` concept — a replica's sync state.
///
/// Two orthogonal entity-valued fields, both keyed on the replica entity
/// (the `tonk/sync` fact's `this`), on the profile meta branch — private,
/// per-device-per-space, never replicated:
///
/// - `enabled` — the DURABLE pause *preference* (`sync:active` /
///   `sync:paused`). The user toggles it; the service worker reads it to
///   decide whether to sync this replica. Survives a worker restart.
/// - `status` — the live *observation* (`sync:synced` / `sync:syncing` /
///   `sync:offline`), written to the OVERLAY by the sweep (transient).
///
/// Keeping them separate avoids overloading one value: the chip reads
/// `enabled` for paused-vs-running and `status` for the running detail.
pub mod sync {
    use super::{Attribute, Entity};

    /// Whether auto-sync is on for a replica — `true` syncing, `false` paused.
    ///
    /// A boolean preference, not an entity URI: pause is simply on or off. Lives
    /// on the replica entity (profile meta branch, private), so pausing on this
    /// device never reaches other members. Cardinality one — toggling
    /// supersedes the prior value rather than accumulating.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.sync")]
    #[pick(last)]
    pub struct Enabled(pub bool);

    /// The live sync *observation* — one of many variants (`sync:idle` /
    /// `sync:pending` / `sync:offline` / `sync:local` / `sync:paused`). An
    /// entity URI because it is multi-valued, unlike the boolean preference.
    /// Written to the `state:here` overlay so the sealed chip reads it.
    /// Cardinality one, so the chip's fold always sees the latest, never a
    /// stale accumulated value.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.sync")]
    #[pick(last)]
    pub struct Status(pub Entity);
}

/// Attributes for the `tonk:site` concept — a tab's location and matched route.
///
/// Keyed on the per-tab `site` entity (the `X-Tonk-Site` value, a `site:<uuid>`
/// parsed to an [`Entity`]), stamped by the service worker onto the
/// Level-0-resolved branch's overlay. All cardinality one: a navigation
/// re-stamps the same entity and supersedes, so the site always reflects the
/// tab's latest location + route. Route models pick whichever of these they
/// need (e.g. `replica`) as their own fields, so they resolve on the site entity.
///
/// [`Entity`]: dialog_corpus::Entity
pub mod site {
    use super::{Attribute, Entity};

    /// The matched document path on this site.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.site")]
    #[pick(last)]
    pub struct Path(pub String);

    /// The document fragment (URL hash) on this site.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.site")]
    #[pick(last)]
    pub struct Anchor(pub String);

    /// The space (repository name) the tab is on — the `did:key:…` routing key
    /// parsed from the URL's `/space/{segment}` prefix.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.site")]
    #[pick(last)]
    pub struct Space(pub String);

    /// The active branch name the tab is on — the `{branch}` component parsed
    /// from the space segment (`{branch}@{name}`, defaults to `"main"`).
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.site")]
    #[pick(last)]
    pub struct Branch(pub String);

    /// The active replica entity for this site (this device's replica of the
    /// space the tab is on).
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.site")]
    #[pick(last)]
    pub struct Replica(pub Entity);

    /// The branch the tab is on, as an ENTITY.
    ///
    /// The twin of [`Branch`], which is the branch's NAME: the name is
    /// the `{branch}` half of a `{branch}@{repo}` location token, which
    /// is how a display scopes its queries, and a branch entity there
    /// would name no branch. This is the same branch as a node in the
    /// graph, so a view can walk from where a tab is to what that
    /// branch follows:
    ///
    /// ```text
    /// site -> branch-entity -> branch/upstream -> branch/replica
    ///                                          -> replica/subject
    /// ```
    ///
    /// Derived from `(replica, name)` at stamp time, so it cannot
    /// disagree with the name beside it.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.site")]
    #[pick(last)]
    pub struct BranchEntity(pub Entity);

    /// The branch the PROFILE is on, whichever repository the tab is
    /// on: the account's branch when signed in, an upstream-less one
    /// when not. What a view interpolates into `{profile-branch}@profile:tonk`
    /// to reach the profile from a space, in place of a `main` that was
    /// only ever right while the profile had one branch.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.site")]
    #[pick(last)]
    pub struct ProfileBranch(pub String);

    /// The matched route entity (the route-table entry that matched the path).
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.site")]
    #[pick(last)]
    pub struct Route(pub Entity);

    /// The matched route's concept — the model the shell mounts on the site.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.site")]
    #[pick(last)]
    pub struct Concept(pub Entity);
}

/// Attributes for the durable `tonk:route` table the SW reads to build its
/// matchit router: a path pattern → the route model to mount.
pub mod route {
    use super::{Attribute, Entity};

    /// The axum/matchit path pattern, fed to `matchit::insert`.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.route")]
    #[pick(last)]
    pub struct Path(pub String);

    /// The route model to mount when this path matches.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.route")]
    #[pick(last)]
    pub struct Concept(pub Entity);
}

/// Attributes describing a seed update this device has looked for —
/// overlay-only, so they die with the worker rather than replicating a
/// device-local observation.
pub mod check {
    use super::{Attribute, Entity};

    /// The in-flight check's own transient entity, stamped on the
    /// replica while a check runs.
    ///
    /// Presence is the state — the attribute is asserted before the
    /// fetch and retracted when the check settles. It holds the
    /// transient rather than a boolean so a marker stranded by a
    /// crashed worker is identifiable, and a second check cannot
    /// silently clobber the first's record.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.replica")]
    #[pick(last)]
    pub struct Checking(pub Entity);

    /// When the last check completed on this device.
    ///
    /// Kept apart from [`Checking`] so it survives the next check
    /// starting: one status field would have to overwrite the previous
    /// result to say "pending".
    #[derive(Attribute, Clone, PartialEq, PartialOrd)]
    #[domain("xyz.tonk.replica")]
    #[pick(last)]
    pub struct Checked(pub f64);

    /// Why the last check failed, asserted only on failure.
    ///
    /// Text rather than a case: an unreachable source and a malformed
    /// document are different problems and the message is the useful
    /// part.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.replica")]
    #[pick(last)]
    pub struct Failure(pub String);
}

/// Attributes recording what a seed version seeded, one per component
/// kind, on the seed version's own entity.
///
/// The kinds are split rather than folded into one `component` attribute
/// because retraction differs by kind — a `view!:` retracts from a pin, a
/// `concept!:` needs the concept already on the branch, a `rule!:` wants
/// its effect URI — and the order matters (a concept retracted before the
/// views naming it would dangle). Separate attributes carry the kind in
/// the data, so an upgrade never has to re-derive it.
///
/// Cardinality-many: one seed version seeds many components. The values
/// are the component entities.
pub mod seed {
    use super::{Attribute, Entity};

    /// Where this seed was fetched from.
    ///
    /// The entity is the content hash alone, so two devices installing
    /// the same bytes converge; the source rides alongside because a
    /// custom seed is a different URL at the same shape.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.seed")]
    #[pick(last)]
    pub struct Source(pub String);

    /// The seed this one replaced, or `seed:none` on a first install.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.seed")]
    #[pick(last)]
    pub struct Prior(pub Entity);

    /// The installed seed an available one would supersede.
    ///
    /// The backlink that makes an available seed answerable on its own
    /// ("this is an update to what you are running") rather than only by
    /// joining it against the space's install record.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.seed")]
    #[pick(last)]
    pub struct Replaces(pub Entity);

    /// The version of the commit that installed this seed.
    ///
    /// A version, not a revision: a revision includes the tree the commit
    /// produces, so a fact inside a commit can never name it, while a
    /// version — the issuer's line and a counter — is knowable before the
    /// batch is written. That is what lets the record ride the same
    /// commit as the claims it describes.
    ///
    /// It is also the record of WHAT the seed installed: a commit's
    /// history lists every claim it wrote, so an upgrade inverts those
    /// assertions and the router reads which of them were routes. Neither
    /// needs a per-component tag, which could not name heads whose
    /// identity is content-derived anyway.
    ///
    /// Base58 of the version's key bytes, which round-trip through
    /// `Version::from_key_bytes` — its entity is a one-way hash.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.seed")]
    #[pick(last)]
    pub struct Version(pub String);

    /// The version of the commit that installed this seed, which holds its
    /// whole library.
    ///
    /// An upgrade reverts the install it replaces, and a commit records only
    /// what it changes. An install that reverts everything first and then
    /// asserts its library in a commit of its own records all of it, so the
    /// next upgrade can revert that one commit. Encoded like [`Version`].
    ///
    /// Kept apart from [`Version`], which installs written before carry and
    /// which releases from before read to find the install to upgrade. A
    /// worker from one of them, still running on a device until its
    /// successor takes over, finds no install on a space recorded this way
    /// and leaves it alone, rather than moving it back to its own library
    /// over what the space chose since.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.seed")]
    #[pick(last)]
    pub struct InstallVersion(pub String);
}

/// Attributes for transient *command* concepts — the effect triggers
/// dispatched to typed-Rust handlers after a commit. A command is a
/// plain concept marked transient; these are the fields its triggers
/// carry.
pub mod command {
    use super::Attribute;

    /// The space name read from the Add Space form's submit event:
    /// `event.currentTarget.elements.name.value` (the `<wa-input
    /// name="name">` inside the `<form onsubmit=space/create>`).
    ///
    /// The `the:` is a `dom.event.*` read-path so the notation event
    /// layer populates it from the form on submit. The handler decodes
    /// the command by this same attribute — form source and handler
    /// decode agree on one attribute. Written kebab-case
    /// (`current-target`); the event layer converts to `currentTarget`
    /// at read time. The struct is named `Value` because the attribute
    /// is `…elements.name/value` (domain + `/value`).
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("dom.event.current-target.elements.name")]
    pub struct Value(pub String);

    /// The address read from the registration form's submit event:
    /// `event.currentTarget.elements.email.value` (the `<wa-input
    /// name="email">` inside `<form onsubmit=account/register>`).
    ///
    /// Same read-path convention as [`Value`]: one word, so the input's
    /// `name` and the attribute segment agree without kebab→camel
    /// conversion getting in the way.
    /// Marks a transient as an account registration, and not the
    /// address lookup that shares its shape.
    ///
    /// `CheckEmail` and `RegisterAccount` were both `{this, email}`, and
    /// decode does not consider concept identity — so every keystroke's
    /// lookup ALSO decoded as a registration, and the worker asked the
    /// page to run a passkey ceremony while the user was still typing.
    ///
    /// An `Entity`, not a `String`: the value (`tonk:register-account`)
    /// has a `:`, and the worker's untagged `Value` decode reads any
    /// `:`-bearing string as an `Entity`.
    pub mod register {
        use super::super::Entity;
        use super::Attribute;

        /// The marker only a registration carries.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.current-target.dataset")]
        pub struct RegisterAccount(pub Entity);
    }

    pub mod email {
        use super::Attribute;

        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.current-target.elements.email")]
        pub struct Value(pub String);
    }

    /// The remote URL read from a space form's submit event:
    /// `event.currentTarget.elements.remote.value` (the `<wa-input
    /// name="remote">` inside the create / enable-sync forms).
    ///
    /// Single word `remote` (not `remote-url`) deliberately: every
    /// path segment is kebab→camel-cased at read time, so a hyphen
    /// would force the input's `name` to be `remoteUrl`. Keeping it one
    /// word lets the form field and the read-path agree on `remote`.
    ///
    /// Optional in practice: an empty input coerces to `""` (the input
    /// element still resolves, so the field is never *unresolved*), and
    /// the handler reads `""` as "no remote — local-only".
    pub mod remote {
        use super::Attribute;

        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.current-target.elements.remote")]
        pub struct Value(pub String);
    }

    /// The revocation relay read from the same submit event as the
    /// remote: `event.currentTarget.elements.revocation.value` (the
    /// hidden `<input name="revocation">` that
    /// `<tonk-default-remote relay-field="revocation">` fills).
    ///
    /// Its own module so the struct can be named `Value`, like every
    /// other control read here. The name is load-bearing: the struct
    /// name IS the attribute's last segment, and that segment is the JS
    /// property the event layer reads off the control. A `RevocationUrl`
    /// here would mint `…elements.revocation/revocation-url` and send the
    /// extractor after `form.elements.revocation.revocationUrl` —
    /// `undefined`, which aborts the whole command (no claim, no
    /// `preventDefault`) rather than degrading to a blank field.
    pub mod revocation {
        use super::Attribute;

        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.current-target.elements.revocation")]
        pub struct Value(pub String);
    }

    /// Attributes the `tonk:load` command carries.
    ///
    /// Unlike the other commands these are NOT `dom.event` read-paths: a
    /// `<tonk-site>` asserts this transient programmatically (not from a form
    /// submit), supplying the values directly. The handler stamps the tab's
    /// `tonk:site` onto the command's `this` (the `site:<uuid>` the `<tonk-site>`
    /// minted) on the origin branch's overlay — the same work the legacy `/site`
    /// endpoint did, now triggered through the regular transact path so a nested
    /// `<tonk-site>` routes via its ancestor `<tonk-repository>`/`<tonk-branch>`
    /// context with no special fetch.
    pub mod load {
        use super::Attribute;

        /// The route path the tab is at (e.g. `/`, `/inspector`). The handler
        /// matches it against the origin branch's `route!` table. Named so the
        /// attribute is `xyz.tonk.site/path` — the same attribute the stamped
        /// `Site` records the path under, so the command and the fact align.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.site")]
        pub struct Path(pub String);
    }

    /// Attributes the `tonk:invite` command reads from its submit event.
    ///
    /// The membership keypair is generated by the worker handler (so its
    /// private seed can be written to the session overlay), so the
    /// command carries no audience DID — only the click's timestamp,
    /// which makes each invocation a distinct transient so repeated Share
    /// clicks reliably re-fire the handler (and rotate the credential).
    pub mod invite {
        use super::super::Entity;
        use super::Attribute;

        /// The event timestamp, read from the share form's submit event
        /// (`event.timeStamp`, a `DOMHighResTimeStamp` — a double, so the
        /// field is `f64`/`Float`). The struct is named `TimeStamp` so the
        /// derived attribute is `dom.event/time-stamp`, matching the
        /// command's `the:`.
        #[derive(Attribute, Clone, PartialEq, PartialOrd)]
        #[domain("dom.event")]
        pub struct TimeStamp(pub f64);

        /// A per-command marker read from a `data-invite` attribute on the
        /// share form. Its sole purpose is to give `tonk:invite` an attribute
        /// no other command carries: a transient command is matched by which
        /// attributes it carries, and `tonk:invite` + `tonk:pause-sync` would
        /// otherwise share an identical `{this, time}` shape and BOTH decode
        /// from one transient (so pausing also minted an invite). A distinct
        /// marker per command makes their shapes differ, so each transient
        /// decodes as exactly one command. The derived attribute is
        /// `dom.event.current-target.dataset/invite`.
        /// An `Entity`, not a `String`: the marker value (`tonk:invite`) has a
        /// `:`, and the worker's untagged `Value` decode reads any `:`-bearing
        /// string as an `Entity`. A `String` field would then fail to decode
        /// the fact (`Entity(tonk:invite)` ≠ Text).
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.current-target.dataset")]
        pub struct Invite(pub Entity);

        /// The target space DID — the repository to mint the invite for.
        /// Lets `tonk:invite` be dispatched from the profile branch: the
        /// FAB's routeless share claim asserts this attribute so the
        /// worker's `InviteHandler` can read the target from the raw facts
        /// (`invite_space_from_facts`) instead of the dispatch origin
        /// (`CommandEnv::origin`, empty for a routeless profile-branch
        /// dispatch).
        ///
        /// NOT a field on [`crate::command::Invite`]: every existing space's
        /// `tonk:invite` descriptor is frozen without it (see that type's
        /// doc), so it stays a fact the handler reads opportunistically,
        /// mirroring `pause_sync::Space`'s intent without being a matched
        /// concept field. The derived attribute is `xyz.tonk.invite/space`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.invite")]
        pub struct Space(pub Entity);
    }

    /// Attributes the `tonk:enable-sync` command carries.
    ///
    /// The share control dispatches this routelessly when a user accepts the
    /// offer to turn sync on, so the target space and the endpoint both travel
    /// on the transient rather than being inferred from a dispatch origin.
    pub mod enable_sync {
        use super::super::Entity;
        use super::Attribute;

        /// The submit event's timestamp. Makes each acceptance a distinct
        /// transient, and is echoed back on any refusal so the share control
        /// can match a result to the click that caused it.
        #[derive(Attribute, Clone, PartialEq, PartialOrd)]
        #[domain("dom.event")]
        pub struct TimeStamp(pub f64);

        /// The marker giving this command an attribute no other command
        /// carries, so a transient decodes as exactly one command. Same role
        /// as [`super::invite::Invite`]; the derived attribute is
        /// `dom.event.current-target.dataset/enable-sync`.
        ///
        /// An `Entity`, not a `String`: the value (`tonk:enable-sync`) has a
        /// `:`, and the worker's untagged `Value` decode reads any `:`-bearing
        /// string as an `Entity`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.current-target.dataset")]
        pub struct EnableSync(pub Entity);

        /// The space to attach the remote to.
        ///
        /// An `Entity` for the same reason as [`EnableSync`]: the value is a
        /// `did:key:…`, and the worker's untagged `Value` decode reads any
        /// `:`-bearing string as an `Entity`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.enable-sync")]
        pub struct Space(pub Entity);

        /// The UCAN access-service endpoint to attach as `origin`.
        ///
        /// Read from the raw facts rather than being a matched field: a URL
        /// round-trips through JSON and the worker's untagged `Value` decode
        /// picks `Entity` for any string with a `:`, so a `String`-typed field
        /// would never decode one. The handler tolerates both representations,
        /// the same way `remote_from_facts` does for `CreateSpace`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.enable-sync")]
        pub struct Remote(pub String);

        /// Explicit immutable-artifact relay attached beside the remote.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.enable-sync")]
        pub struct RevocationUrl(pub String);

        /// Present when the caller wants an invite minted once the remote is
        /// attached. Absent means attach only.
        ///
        /// An `Entity` for the same reason as [`EnableSync`]: the sentinel
        /// value (`tonk:share`) carries a `:`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.enable-sync")]
        pub struct Share(pub Entity);
    }

    /// Attributes the `tonk:check-update` command carries.
    pub mod check_update {
        use super::super::Entity;
        use super::Attribute;

        /// The space to check, as its subject `did:key`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.check-update")]
        pub struct Space(pub Entity);
    }

    pub mod pause_sync {
        use super::super::Entity;
        use super::Attribute;

        /// The per-command marker — `tonk:pause-sync`'s distinct attribute, so
        /// it never shares a shape with `tonk:invite` (see
        /// [`super::invite::Invite`]). An `Entity` for the same reason as the
        /// invite marker. The derived attribute is
        /// `dom.event.current-target.dataset/pause-sync`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.current-target.dataset")]
        pub struct PauseSync(pub Entity);

        /// The target space DID (its subject `did:key`). The pause affordance
        /// (the FAB's `<ui-sync-status>`) carries this so the command names the
        /// space to pause explicitly, rather than the handler reading it off
        /// the dispatch origin. That lets the command be defined and dispatched
        /// on the PROFILE branch — the FAB depends on nothing seeded per-space.
        /// The derived attribute is `xyz.tonk.pause-sync/space`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.pause-sync")]
        pub struct Space(pub Entity);
    }

    /// Attributes the `tonk:delete-account` command carries. Dispatched
    /// from the hub's settings page on the PROFILE branch; the address
    /// is the person's retyped confirmation.
    pub mod delete_account {
        use super::Attribute;

        /// The account email retyped to confirm the deletion. The derived
        /// attribute is `xyz.tonk.delete-account/email`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.delete-account")]
        pub struct Email(pub String);
    }

    /// Attributes the `tonk:authorize-device` command carries: a waiting
    /// process (the CLI) asked this browser to delegate the account to
    /// its key, and the person approved.
    pub mod authorize_device {
        use super::super::Entity;
        use super::Attribute;

        /// The device DID the delegation is addressed to. The derived
        /// attribute is `xyz.tonk.authorize-device/audience`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.authorize-device")]
        pub struct Audience(pub Entity);

        /// Where the waiting process listens, base58 over the URL: a
        /// bare URL string carries a `:` and would decode as an entity.
        /// The derived attribute is `xyz.tonk.authorize-device/callback`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.authorize-device")]
        pub struct Callback(pub String);

        /// The account required by a scoped agent handoff; never an authorization grant.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.authorize-device")]
        pub struct ExpectedAccount(pub Entity);

        /// The name the waiting process gave itself. The derived
        /// attribute is `xyz.tonk.authorize-device/name`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.authorize-device")]
        pub struct Name(pub String);
    }

    /// Attributes the `tonk:add-passkey` command carries.
    pub mod add_passkey {
        use super::super::Entity;
        use super::Attribute;

        /// The per-command marker, so `{this}` alone never decodes as
        /// some other command. The derived attribute is
        /// `dom.event.current-target.dataset/add-passkey`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.current-target.dataset")]
        pub struct AddPasskey(pub Entity);
    }

    /// Attributes the `tonk/rename-repository` command carries when the FAB
    /// dispatches it from the PROFILE branch.
    pub mod rename_repository {
        use super::super::Entity;
        use super::Attribute;

        /// The new repository name, read from the chip's `<inline-editable>` on
        /// commit. The derived attribute is
        /// `dom.event.current-target/value`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.current-target")]
        pub struct Value(pub String);

        /// The target space DID — the repository to rename. Read by the handler
        /// in place of the dispatch origin, so the command can be defined and
        /// dispatched on the PROFILE branch and the FAB depends on nothing
        /// seeded per-space. Mirrors `pause_sync::Space`. The derived attribute
        /// is `xyz.tonk.rename-repository/space`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.rename-repository")]
        pub struct Space(pub Entity);

        /// Per-command marker. Decoding matches on which ATTRIBUTES are
        /// present, never on their values — so a same-named `Rename` marker
        /// here and in `command::rename` would both derive
        /// `dom.event.current-target.dataset/rename`, making this command's
        /// attribute set a strict subset of `profile/rename`'s and letting a
        /// repo-rename transient decode as BOTH commands (the bug this type
        /// name fixes: renaming a space's repository was also renaming the
        /// user's profile). What keeps the two shapes disjoint is a
        /// DISTINCT ATTRIBUTE, not a distinct marker VALUE — same precedent
        /// as `command::remove::Remove` (`space/remove`'s `data-remove`,
        /// deliberately not `data-subject`, so it can't also decode every
        /// rename). The derived attribute is
        /// `dom.event.current-target.dataset/rename-repository`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.current-target.dataset")]
        pub struct RenameRepository(pub Entity);
    }

    /// Attributes the `profile/rename` command reads from the identity
    /// chip's `<inline-editable>` commit event.
    pub mod rename {
        use super::super::Entity;
        use super::Attribute;

        /// The new name, read from `event.currentTarget.value` on commit
        /// (blur/Enter) — the same read-path the repo-title editable uses.
        /// The struct is named `Value` so the attribute is
        /// `dom.event.current-target/value`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.current-target")]
        pub struct Value(pub String);

        /// Per-command marker read from the editable's `data-rename`
        /// attribute. Gives `profile/rename` an attribute the declarative
        /// `tonk/rename-repository` transient does NOT carry, so a
        /// repo-title edit (which also writes `current-target/value`)
        /// never also decodes as a `ProfileRename`. An `Entity` because
        /// the marker value (`tonk:profile`) carries a `:` — see the
        /// invite marker note. Derived attribute:
        /// `dom.event.current-target.dataset/rename`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.current-target.dataset")]
        pub struct Rename(pub Entity);
    }

    /// Attributes the `space/remove` command reads from its submit event.
    pub mod remove {
        use super::super::Entity;
        use super::Attribute;

        /// The subject DID of the space to remove, read from the Hub
        /// confirm form's `data-remove` attribute. Deliberately NOT
        /// `dataset/subject`: the declarative `tonk/rename-repository`
        /// transient (core.yaml) already carries `dataset/subject`, and
        /// a remove command matched on `subject` alone would ALSO decode
        /// every rename — deleting the space being renamed. The
        /// distinctly named attribute is both the payload and the
        /// command's unique shape, so no separate marker field is
        /// needed. An `Entity` because the value (a did:key) carries a
        /// `:` — see the invite marker note. Derived attribute:
        /// `dom.event.current-target.dataset/remove`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.current-target.dataset")]
        pub struct Remove(pub Entity);
    }

    /// Attributes of the `member/promote` command, dispatched by the FAB's
    /// roster once the page has minted the admin hop.
    pub mod enroll {
        use super::Attribute;

        /// The address to register the account under. Absent on a
        /// re-enrollment, where the account's recorded address stands:
        /// derived attribute `xyz.tonk.enroll/email`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.enroll")]
        pub struct Email(pub String);

        /// The account-signed deposits a passkey ceremony minted, hex,
        /// joined by commas. Empty on a resend, where the worker chains
        /// a device-issued set through the `root -> device` grant
        /// instead.
        ///
        /// One string rather than a list because a command's fields are
        /// scalars, and these travel together or not at all.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.enroll")]
        pub struct Deposits(pub String);

        /// The passkey custody space's DID, which the carried recovery
        /// invocation acts on: derived attribute
        /// `xyz.tonk.enroll/custody`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.enroll")]
        pub struct Custody(pub String);

        /// The custody space's consent to being provisioned by this
        /// account, hex: derived attribute `xyz.tonk.enroll/consent`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.enroll")]
        pub struct Consent(pub String);

        /// The pre-signed cell write the ceremony minted, hex: derived
        /// attribute `xyz.tonk.enroll/recovery`.
        ///
        /// Enrollment verifies it and activation performs it, so a
        /// signup finishes in one act rather than leaving custody to a
        /// step that can be missed.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.enroll")]
        pub struct Recovery(pub String);

        /// The sealed account secret the recovery write publishes, hex:
        /// derived attribute `xyz.tonk.enroll/sealed`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.enroll")]
        pub struct Sealed(pub String);
    }

    /// Attributes of `document/replace`: replace the one occurrence of a quoted passage. Declared in
    /// `tonk-core/assets/library/document.yaml`; handled by `tonk-document`.
    pub mod document_replace {
        use super::super::Entity;
        use super::Attribute;

        /// The document entity. Derived attribute: `xyz.tonk.document.replace/document`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.replace")]
        pub struct Document(pub Entity);

        /// The passage to replace; it must occur exactly once. Derived attribute: `xyz.tonk.document.replace/find`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.replace")]
        pub struct Find(pub String);

        /// The replacement text. Derived attribute: `xyz.tonk.document.replace/with`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.replace")]
        pub struct With(pub String);
    }

    /// Attributes of `document/insert`: insert text after the one occurrence of a quoted passage. Declared in
    /// `tonk-core/assets/library/document.yaml`; handled by `tonk-document`.
    pub mod document_insert {
        use super::super::Entity;
        use super::Attribute;

        /// The document entity. Derived attribute: `xyz.tonk.document.insert/document`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.insert")]
        pub struct Document(pub Entity);

        /// The passage to insert after; it must occur exactly once. Derived attribute: `xyz.tonk.document.insert/after`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.insert")]
        pub struct After(pub String);

        /// The text to insert. Derived attribute: `xyz.tonk.document.insert/text`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.insert")]
        pub struct Text(pub String);
    }

    /// Attributes of `document/splice`: exact range edit, read at `heads`. Declared in
    /// `tonk-core/assets/library/document.yaml`; handled by `tonk-document`.
    pub mod document_splice {
        use super::super::Entity;
        use super::Attribute;

        /// The document entity. Derived attribute: `xyz.tonk.document.splice/document`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.splice")]
        pub struct Document(pub Entity);

        /// The heads the range was computed against, hex hashes separated by spaces. Derived attribute: `xyz.tonk.document.splice/heads`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.splice")]
        pub struct Heads(pub String);

        /// Start of the range, UTF-16 units. Derived attribute: `xyz.tonk.document.splice/at`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.splice")]
        pub struct At(pub u64);

        /// Units to delete. Derived attribute: `xyz.tonk.document.splice/delete`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.splice")]
        pub struct Delete(pub u64);

        /// The text to insert. Derived attribute: `xyz.tonk.document.splice/text`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.splice")]
        pub struct Text(pub String);

        /// Stable Unix timestamp supplied by a retryable splice.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.splice")]
        pub struct Time(pub i64);
    }

    /// Attributes of `document/put`: write one value of a table document. Declared in
    /// `tonk-core/assets/library/document.yaml`; handled by `tonk-document`.
    pub mod document_put {
        use super::super::Entity;
        use super::Attribute;

        /// The document entity. Derived attribute: `xyz.tonk.document.put/document`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.put")]
        pub struct Document(pub Entity);

        /// Slash-separated path, e.g. `sheets/<id>/cells/B2`. Derived attribute: `xyz.tonk.document.put/path`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.put")]
        pub struct Path(pub String);

        /// The value as text; widths and heights are parsed as numbers. Derived attribute: `xyz.tonk.document.put/value`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.put")]
        pub struct Value(pub String);
    }

    /// Attributes of `document/remove`: remove one value of a table document, or a whole sheet. Declared in
    /// `tonk-core/assets/library/document.yaml`; handled by `tonk-document`.
    pub mod document_remove {
        use super::super::Entity;
        use super::Attribute;

        /// The document entity. Derived attribute: `xyz.tonk.document.remove/document`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.remove")]
        pub struct Document(pub Entity);

        /// Slash-separated path. Derived attribute: `xyz.tonk.document.remove/path`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.remove")]
        pub struct Path(pub String);
    }

    /// Attributes of `document/restore`: make the content equal to a past version. Declared in
    /// `tonk-core/assets/library/document.yaml`; handled by `tonk-document`.
    pub mod document_restore {
        use super::super::Entity;
        use super::Attribute;

        /// The document entity. Derived attribute: `xyz.tonk.document.restore/document`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.restore")]
        pub struct Document(pub Entity);

        /// The past version's heads, hex hashes separated by spaces. Derived attribute: `xyz.tonk.document.restore/heads`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.document.restore")]
        pub struct Heads(pub String);
    }

    /// Attributes of the `account/resend-activation` command, dispatched
    /// by the account panel's resend button while activation is pending.
    pub mod resend {
        use super::Attribute;

        /// The click's timestamp — distinguishes one press from the
        /// next so the transient re-fires, and gives this command an
        /// attribute no other command carries: derived attribute
        /// `xyz.tonk.resend-activation/at`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.resend-activation")]
        pub struct At(pub u64);
    }

    pub mod promote {
        use super::super::Entity;
        use super::Attribute;

        /// The DID the member's membership is keyed on. Derived attribute:
        /// `xyz.tonk.promote/member`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.promote")]
        pub struct Member(pub Entity);

        /// The space the promotion is in: dispatched routeless from the FAB,
        /// the command names its target rather than firing on it.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.promote")]
        pub struct Space(pub Entity);

        /// The hop the page minted under the passkey, `promoter-account ->
        /// member` over the space at `/`, as base58 of the serialized chain.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.promote")]
        pub struct Chain(pub String);
    }

    /// Attributes of the `space/publish` command.
    pub mod publish {
        use super::super::Entity;
        use super::Attribute;

        /// The space to make readable by anyone: dispatched routeless from
        /// the FAB, the command names its target. Derived attribute:
        /// `xyz.tonk.publish/space`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.publish")]
        pub struct Space(pub Entity);

        /// The click's timestamp, so a repeated press is a new command.
        #[derive(Attribute, Clone, PartialEq, PartialOrd)]
        #[domain("xyz.tonk.publish")]
        pub struct Time(pub f64);
    }

    /// Attributes of the `space/unpublish` command.
    pub mod unpublish {
        use super::super::Entity;
        use super::Attribute;

        /// The space to make private again. Derived attribute:
        /// `xyz.tonk.unpublish/space`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.unpublish")]
        pub struct Space(pub Entity);

        /// The click's timestamp, so a repeated press is a new command.
        #[derive(Attribute, Clone, PartialEq, PartialOrd)]
        #[domain("xyz.tonk.unpublish")]
        pub struct Time(pub f64);
    }

    /// Attributes of the `space/invite-agent` command.
    pub mod invite_agent {
        use super::super::Entity;
        use super::Attribute;

        /// The agent to let into the space: its agent space's subject DID.
        /// Derived attribute: `xyz.tonk.invite-agent/agent`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.invite-agent")]
        pub struct Agent(pub Entity);

        /// The space to let it into. Derived attribute:
        /// `xyz.tonk.invite-agent/space`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.invite-agent")]
        pub struct Space(pub Entity);

        /// When it was asked, so asking again is a new command.
        #[derive(Attribute, Clone, PartialEq, PartialOrd)]
        #[domain("xyz.tonk.invite-agent")]
        pub struct Time(pub f64);
    }

    /// Attributes of the `space/invite-email` command.
    pub mod invite_email {
        use super::super::Entity;
        use super::Attribute;

        /// The address of the account to let in, as typed. Derived
        /// attribute: `xyz.tonk.invite-email/email`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.invite-email")]
        pub struct Email(pub String);

        /// The space to let it into. Derived attribute:
        /// `xyz.tonk.invite-email/space`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("xyz.tonk.invite-email")]
        pub struct Space(pub Entity);

        /// When it was asked, so asking again is a new command.
        #[derive(Attribute, Clone, PartialEq, PartialOrd)]
        #[domain("xyz.tonk.invite-email")]
        pub struct Time(pub f64);
    }

    /// Attributes of the `member/expel` command.
    pub mod expel {
        use super::super::Entity;
        use super::Attribute;

        /// The DID of the member to remove, read from the roster row's
        /// `data-expel`. Distinct from `dataset/remove`, which removes a
        /// space from this device. Derived attribute:
        /// `dom.event.current-target.dataset/expel`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.current-target.dataset")]
        pub struct Expel(pub Entity);
    }

    /// Attributes the `tonk:join` command reads from `<page-mount>`'s
    /// `mount` event. The page delivers the complete URL because the
    /// service worker cannot observe its fragment.
    pub mod join {
        use super::Attribute;

        /// Complete invite URL from `detail.href`.
        #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
        #[domain("dom.event.detail")]
        pub struct Href(pub String);
    }

    /// The **current** shape of every command's fields: one
    /// `xyz.tonk.command.<verb>` namespace per verb.
    ///
    /// Everything above this is the shape commands used to have, and
    /// the reason this module exists. A command is matched
    /// structurally — the set of attributes a transient carries is its
    /// whole identity — so spelling a field as the DOM read path that
    /// produced it (`dom.event.current-target.dataset/subject`) made two
    /// unrelated verbs reading the same DOM path the *same concept*.
    ///
    /// Every `marker` field above is that collision being patched by
    /// hand: `Invite` carries one so a `PauseSync` transient (an
    /// identical `{this, time}` otherwise) does not also decode as an
    /// invite; `RenameRepository` and `ProfileRename` each carry one
    /// because both read `currentTarget.value`; `RemoveSpace` reads
    /// `dataset/remove` rather than the honest `dataset/subject` only
    /// because the latter would make every rename decode as a deletion;
    /// `EnableSync` is a whole second command because the first one
    /// shared `CreateSpace`'s trigger attribute.
    ///
    /// Giving each verb its own namespace makes all of that structural:
    /// `xyz.tonk.command.remove-space/subject` and
    /// `xyz.tonk.command.rename-repository/space` cannot collide however
    /// they were typed in, so nominal identity is a *byproduct* of the
    /// naming rather than something a marker field has to reassert. Not
    /// one of these modules needs a marker.
    ///
    /// This is the same rule the module header states for every other
    /// concept — "each concept owns its own attribute namespace so its
    /// descriptor never matches entities of another shape". Commands
    /// were the exception, and the markers were the cost.
    ///
    /// Where a field was *already* domain-shaped (`xyz.tonk.invite/space`,
    /// `xyz.tonk.pause-sync/space`, `xyz.tonk.enable-sync/remote`, the
    /// whole of `promote` / `enroll` / `authorize_device`) the current
    /// command reuses it rather than minting a synonym.
    pub mod current {
        /// `space/create` — make a new space, optionally with a remote.
        pub mod create_space {
            use dialog_query::Attribute;

            /// The space's local name. The create wizard supplies the
            /// `Untitled` sentinel, which the handler uniquifies.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.create-space")]
            pub struct Name(pub String);
        }

        /// `space/create-branch` — give a space a branch it does not have.
        pub mod create_branch {
            use dialog_corpus::Entity;
            use dialog_query::Attribute;

            /// The space (its subject DID) to make the branch in.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.create-branch")]
            pub struct Space(pub Entity);

            /// The new branch's name.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.create-branch")]
            pub struct Name(pub String);

            /// What the branch starts from: `main` (the space's default
            /// branch as it is now) or `empty` (the standard library and
            /// nothing else). A branch of the same name on the space's
            /// remote takes precedence over either.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.create-branch")]
            pub struct Base(pub String);

            /// The tab's site that asked, whose missing-branch state the
            /// handler clears once the branch exists.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.create-branch")]
            pub struct Site(pub Entity);
        }

        /// `space/remove` — drop a space from this device.
        pub mod remove_space {
            use dialog_corpus::Entity;
            use dialog_query::Attribute;

            /// The space to remove. Called what it is: the old
            /// `dataset/remove` name was chosen only to avoid colliding
            /// with a rename's `dataset/subject`.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.remove-space")]
            pub struct Subject(pub Entity);
        }

        /// `tonk/invite` — mint a repo invite.
        pub mod invite {
            use dialog_query::Attribute;

            /// The activation's timestamp, so repeated Share clicks are
            /// distinct transients and each re-fires the handler
            /// (rotating the credential).
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.invite")]
            pub struct Time(pub f64);
        }

        /// `space/enable-sync` — attach a remote to an existing space.
        pub mod enable_sync {
            use dialog_query::Attribute;

            /// The acceptance's timestamp — one click from the next.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.enable-sync")]
            pub struct Time(pub f64);
        }

        /// `tonk/pause-sync` — toggle a space's background sync.
        pub mod pause_sync {
            use dialog_query::Attribute;

            /// The click's timestamp, so each toggle re-fires.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.pause-sync")]
            pub struct Time(pub f64);
        }

        /// `account/add` — start adding an account to this profile.
        pub mod add_account {
            use dialog_query::Attribute;

            /// The moment it was asked, so asking again re-fires.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.add-account")]
            pub struct Time(pub f64);
        }

        /// `space/share-link` — copy a link that invites someone into the space.
        pub mod share_link {
            use dialog_query::Attribute;

            /// The moment it was asked, so asking again re-fires.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.share-link")]
            pub struct Time(pub f64);
        }

        /// `space/view-members` — show who is in the space.
        pub mod view_members {
            use dialog_query::Attribute;

            /// The moment it was asked, so asking again re-fires.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.view-members")]
            pub struct Time(pub f64);
        }

        /// `agent/connect` — invite an agent into the space.
        pub mod connect_agent {
            use dialog_query::Attribute;

            /// The moment it was asked, so asking again re-fires.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.connect-agent")]
            pub struct Time(pub f64);
        }

        /// `space/connect` — connect this space, or confirm the email that
        /// would, as the bar's condition offers.
        pub mod connect_space {
            use dialog_query::Attribute;

            /// The moment it was asked, so asking again re-fires.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.connect-space")]
            pub struct Time(pub f64);
        }

        /// `devtools/inspect` — open the introspection overlay in the tab
        /// that asked, to pick a display to look inside.
        pub mod inspect {
            use dialog_query::Attribute;

            /// The moment it was asked, so asking again re-fires.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.inspect")]
            pub struct Time(pub f64);
        }

        /// `tonk/home` — take the page that asked back to the hub.
        pub mod home {
            use dialog_query::Attribute;

            /// The moment it was asked, so going home twice re-fires.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.home")]
            pub struct Time(pub f64);
        }

        /// `tonk/add-profile` — rotate onto a fresh profile and open the
        /// account ceremony on it.
        pub mod add_profile {
            use dialog_query::Attribute;

            /// The click's timestamp, so a second attempt after a
            /// cancelled ceremony re-fires rather than deduplicating.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.add-profile")]
            pub struct Time(pub f64);
        }

        /// `tonk/sign-out` — leave the account on the active branch.
        pub mod sign_out {
            use dialog_query::Attribute;

            /// The click's timestamp, so signing out again re-fires
            /// rather than deduplicating.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.sign-out")]
            pub struct Time(pub f64);
        }

        /// `account/sign-in-via` — sign this browser in through another
        /// deployment that holds the account.
        pub mod sign_in_via {
            use dialog_query::Attribute;

            /// The deployment holding the account, as an origin
            /// (`https://tonk.network`).
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.sign-in-via")]
            pub struct Via(pub String);
        }

        /// `account/finish-sign-in-via` — install what that deployment
        /// answered.
        pub mod finish_sign_in_via {
            use dialog_query::Attribute;

            /// The page address the answer came back on, fragment
            /// included: the grant rides the fragment.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.finish-sign-in-via")]
            pub struct Url(pub String);
        }

        /// `tonk/switch-profile` — make another profile on this browser
        /// the active one.
        pub mod switch_profile {
            use dialog_query::Attribute;

            /// The storage handle of the profile to open — what
            /// `Profile::open` takes. The switcher reads it off the row's
            /// durable `xyz.tonk.roster/name`, so a command can only ever
            /// name a profile the device actually has.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.switch-profile")]
            pub struct Handle(pub String);

            /// The click's timestamp, so switching back to a profile
            /// already switched to re-fires rather than deduplicating.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.switch-profile")]
            pub struct Time(pub f64);
        }

        /// `tonk/rename-repository` — rename a space's repository.
        pub mod rename_repository {
            use dialog_query::Attribute;

            /// The new repository name.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.rename-repository")]
            pub struct Name(pub String);
        }

        /// `profile/rename` — set the signed-in member's display name.
        pub mod profile_rename {
            use dialog_query::Attribute;

            /// The new display name. Distinct from
            /// [`rename_repository::Name`] by namespace alone, which is
            /// what retires both commands' marker fields.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.profile-rename")]
            pub struct Name(pub String);
        }

        /// `member/expel` — revoke a member's access to a space.
        /// `library/install` — add a library component to the space.
        pub mod install_component {
            use dialog_corpus::Entity;
            use dialog_query::Attribute;

            /// The component (`tonk:library/<name>`): which library file.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.install-component")]
            pub struct Component(pub Entity);

            /// The moment it was asked, so installing twice re-fires.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.install-component")]
            pub struct Time(pub f64);
        }

        pub mod expel_member {
            use dialog_corpus::Entity;
            use dialog_query::Attribute;

            /// The DID the member's membership is keyed on.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.expel-member")]
            pub struct Member(pub Entity);
        }

        /// `tonk/join` — redeem an invite URL.
        pub mod join {
            use dialog_query::Attribute;

            /// The complete invite URL, fragment included.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.join")]
            pub struct Url(pub String);
        }

        /// `account/check-email` — is this address already registered?
        pub mod check_email {
            use dialog_query::Attribute;

            /// The address to look up.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.check-email")]
            pub struct Email(pub String);
        }

        /// `account/register` — create the account.
        pub mod register_account {
            use dialog_query::Attribute;

            /// The address to register. Distinct from
            /// [`check_email::Email`] by namespace, which is why a
            /// registration marker is no longer needed to stop every
            /// keystroke's lookup from also running a passkey ceremony.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.register-account")]
            pub struct Email(pub String);
        }

        /// `tonk/add-passkey` — seal the account under a second passkey.
        pub mod add_passkey {
            use dialog_corpus::Entity;
            use dialog_query::Attribute;

            /// The account to add a passkey to.
            ///
            /// The one command here that keeps a single opaque field,
            /// and the one place that is not a workaround: the verb
            /// carries no data, so it needs one attribute simply to be
            /// nameable. Unlike the markers above, it is not there to
            /// separate this command from another that would otherwise
            /// decode identically — the namespace already does that.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.add-passkey")]
            pub struct Account(pub Entity);
        }

        /// `tonk/add-recovery-phrase` — seal the account under the
        /// recovery phrase the page staged.
        pub mod add_recovery_phrase {
            use dialog_corpus::Entity;
            use dialog_query::Attribute;

            /// The account to set a recovery phrase up for. As with
            /// [`super::add_passkey::Account`], the verb carries no data
            /// (the words never ride on a command), so this is what makes
            /// it nameable.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.add-recovery-phrase")]
            pub struct Account(pub Entity);
        }

        /// `tonk/forget-invite` — drop a space's invite row once its
        /// link has been copied.
        pub mod forget_invite {
            use dialog_corpus::Entity;
            use dialog_query::Attribute;

            /// The copy's timestamp, so each one is a distinct transient.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.forget-invite")]
            pub struct Time(pub f64);

            /// The space whose invite row to drop.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.forget-invite")]
            pub struct Space(pub Entity);
        }

        /// `space/replicate` — pull a space the account has but this
        /// device does not.
        pub mod replicate_space {
            use dialog_corpus::Entity;
            use dialog_query::Attribute;

            /// The space to pull, as its subject DID.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.replicate-space")]
            pub struct Space(pub Entity);
        }

        /// `tonk/check-update` — ask whether a newer seed is waiting.
        pub mod check_update {
            use dialog_query::Attribute;

            /// The click's timestamp, so each ask re-fires rather than
            /// decoding as the transient the previous one already made.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.check-update")]
            pub struct Time(pub f64);
        }

        /// `intent/interpret` — what was typed in the command palette.
        pub mod intent_interpret {
            use dialog_corpus::Entity;
            use dialog_query::Attribute;

            /// The palette opening it belongs to: one per opening, made by
            /// the page.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("tonk.dialog.intent.interpret")]
            pub struct Expression(pub Entity);

            /// Exactly what is typed.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("tonk.dialog.intent.interpret")]
            pub struct Input(pub String);

            /// The tab's site entity.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("tonk.dialog.intent.interpret")]
            pub struct Site(pub Entity);

            /// When it was typed, so typing the same line again re-fires.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("tonk.dialog.intent.interpret")]
            pub struct Time(pub f64);
        }

        /// `intent/suggest` — what a line typed in the command palette
        /// could mean. The fields every ask carries; the optional ones
        /// (`subject`, `site`, `expression`, `memory`) are read from the
        /// command's rows by the provider.
        pub mod intent_suggest {
            use dialog_query::Attribute;

            /// What was typed; empty asks what can be done without saying
            /// more.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("tonk.dialog.intent.suggest")]
            pub struct Input(pub String);

            /// The caller's clock in milliseconds.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("tonk.dialog.intent.suggest")]
            pub struct Now(pub f64);

            /// How many readings at most.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("tonk.dialog.intent.suggest")]
            pub struct Max(pub u64);
        }

        /// `site/select` — what the page in a tab has selected.
        pub mod site_select {
            use dialog_corpus::Entity;
            use dialog_query::Attribute;

            /// The tab's site entity (`window.tonk.context.site`).
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.site-select")]
            pub struct Site(pub Entity);

            /// The selected text; empty when the selection was cleared.
            #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
            #[domain("xyz.tonk.command.site-select")]
            pub struct Text(pub String);

            /// When it changed, so the same selection reported again
            /// re-fires.
            #[derive(Attribute, Clone, PartialEq, PartialOrd)]
            #[domain("xyz.tonk.command.site-select")]
            pub struct Time(pub f64);
        }
    }
}

/// Attributes on the transient overlay row answering "is this address
/// registered?" for the registration form.
///
/// Overlay-only, deliberately. The form asks as the user types, so a
/// durable fact per answer would write a row per keystroke into a branch
/// that syncs. The overlay is per-session and unreplicated, which is
/// what a question about a half-typed address deserves.
/// Attributes of [`crate::CeremonyStatus`]: where a command that needs
/// the person's passkey reports its progress to the page that asked.
/// `state:account-link` — whether THIS DEVICE holds the account's
/// authority on the active branch. Overlay-only: the facts on a branch
/// describe the account and outlive a sign-out there, so linked-ness
/// cannot be read off them.
pub mod account_link {
    use super::{Attribute, Entity};

    /// The account this device is linked to on the active branch.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.link")]
    #[pick(last)]
    pub struct Account(pub Entity);
}

pub mod ceremony_status {
    use super::Attribute;

    /// Which ceremony this row describes: `delete-account`,
    /// `authorize-device`, or `add-passkey`.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.ceremony")]
    #[pick(last)]
    pub struct Ceremony(pub String);

    /// Where the ceremony got to. See [`crate::ceremony_state`].
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.ceremony")]
    #[pick(last)]
    pub struct State(pub String);

    /// What to tell the person, when the state alone does not say:
    /// the reason a ceremony failed, or where a finished one leads.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.ceremony")]
    #[pick(last)]
    pub struct Detail(pub String);
}

pub mod email_status {
    use super::Attribute;

    /// The address the answer is about, so a stale answer for an
    /// address the user has since edited is recognisable as stale.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.email-status")]
    #[pick(last)]
    pub struct Address(pub String);

    /// What the access service said: `unregistered` (create an
    /// account), `active` (sign in), `pending` (sign in, then the
    /// waiting screen), `suspended` (terminal), `invalid` (not an
    /// address at all), or `unavailable` (the service could not be
    /// reached, which is not an answer about the address).
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.email-status")]
    #[pick(last)]
    pub struct State(pub String);
}

/// Attributes on the transient self-identity overlay the topbar chip
/// reads (`state:self`). Overlay-only — never persisted, never replicated.
pub mod identity {
    use super::{Attribute, Entity};

    /// The self profile DID (feeds `<tonk-sigil did=>`). Derived
    /// attribute: `xyz.tonk.identity/did`.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.identity")]
    pub struct Did(pub Entity);

    /// The self display name (the editable chip label). Derived
    /// attribute: `xyz.tonk.identity/name`.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.identity")]
    pub struct Name(pub String);
}

/// Attributes on the profile's own identity facts, written to the
/// profile's meta branch (private, never replicated) and keyed by the
/// profile DID entity.
pub mod profile {
    use super::Attribute;

    /// The member's chosen display name override. Absent until the user
    /// renames themselves; `tonk-worker` falls back to a deterministic
    /// `petname` when it is missing. Cardinality-one (last write wins).
    /// The struct is named `DisplayName` so the derived attribute is
    /// `xyz.tonk.profile/display-name`.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.profile")]
    pub struct DisplayName(pub String);
}

/// Attributes on the device-local roster of profiles this browser knows,
/// kept in the registry profile's repository on a branch that never syncs.
/// One entity per profile storage name; the account, provider, and email
/// stamps are absent for a local workspace.
pub mod roster {
    use super::Attribute;

    /// The storage name the profile opens under: the activation handle.
    ///
    /// The only DURABLE fact about a profile that lives on the device rather
    /// than on that profile's own account branch. The label and address below
    /// are read from there and republished here as overlay facts, which is why
    /// they cannot go stale: nothing persists them.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.roster")]
    #[pick(last)]
    pub struct Name(pub String);

    /// The account name to show for a profile, as of this read.
    ///
    /// OVERLAY ONLY. It lives on the profile whose branch a guest can
    /// actually query, but it describes ANOTHER profile, whose account
    /// branch the guest cannot reach. The worker can open every profile,
    /// so it republishes what it finds each time the roster is read.
    ///
    /// A durable copy here is what the design refused, and rightly: it
    /// would be a second home for a name that is owned elsewhere, free to
    /// disagree after a rename. An overlay fact is rebuilt from the source
    /// on every read and never written down, so there is nothing to drift.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.roster")]
    #[pick(last)]
    pub struct Label(pub String);

    /// The access service a profile's account is attached to, as of this
    /// read. Presence is what the switcher needs: a profile with no
    /// provider is a local workspace, never signed in or signed out.
    ///
    /// OVERLAY ONLY, for the same reason as [`Label`].
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.roster")]
    #[pick(last)]
    pub struct Provider(pub String);

    /// Whether this row is the profile the browser is currently using.
    ///
    /// OVERLAY ONLY. Which profile is active is a property of the running
    /// worker, not of any profile, so it has no durable home at all.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.roster")]
    #[pick(last)]
    pub struct Active(pub bool);
}

/// Root-owned account state replicated through the hidden account repository.
pub mod account {
    use super::{Attribute, Entity};

    /// The account-wide display name. Cardinality-one merge semantics choose a
    /// deterministic winner when linked devices write concurrently.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.account")]
    #[pick(last)]
    pub struct DisplayName(pub String);

    /// Whether this device is linking the account right now. Overlay-only:
    /// the fact's PRESENCE is the state, so it is dropped when the link
    /// settles rather than set false, and a worker that dies mid-link
    /// leaves nothing to clear.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.account")]
    #[pick(last)]
    pub struct Linking(pub bool);

    /// The account's registration state with the access service, as one
    /// of `Registered`, `Active`, or `Suspended`.
    ///
    /// A fact rather than a locally cached HTTP answer, so every device
    /// on the account reads the same status through an ordinary query
    /// and converges on it through sync. Cardinality-one: an account has
    /// one registration state, and concurrent linked-device writes
    /// converge deterministically rather than accumulating.
    ///
    /// A string rather than a typed enum because the value system stores
    /// scalars; [`tonk_account::customer::CustomerStatus`] round-trips
    /// through `as_str`/`parse`, so an unrecognised value read from a
    /// newer build parses as absent rather than as a wrong status.
    ///
    /// [`tonk_account::customer::CustomerStatus`]: https://docs.rs/tonk-account
    /// When enrollment recorded the address, unix seconds.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.account")]
    #[pick(last)]
    pub struct RegisteredAt(pub u64);

    /// When activation was observed, unix seconds. Its presence is what
    /// makes an account served.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.account")]
    #[pick(last)]
    pub struct ActivatedAt(pub u64);

    /// When the service withdrew, unix seconds.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.account")]
    #[pick(last)]
    pub struct SuspendedAt(pub u64);

    /// The derived status label: `case:suspended`, `case:active`,
    /// `case:registered`, `case:retired` or `case:onboarding`, the
    /// first listed that a rule derives. Never written directly — the
    /// deductive rules in `profile.yaml` conclude it, one per case.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.account")]
    #[pick(last)]
    pub struct Status(pub Entity);

    /// When this device minted its onboarding account, unix seconds.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.account")]
    #[pick(last)]
    pub struct OnboardingMintedAt(pub u64);

    /// The local keypair holding the onboarding account.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.account")]
    #[pick(last)]
    pub struct OnboardingCustodian(pub Entity);

    /// When a real account took over from the onboarding one, unix seconds.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.account")]
    #[pick(last)]
    pub struct OnboardingRetiredAt(pub u64);

    /// Why the service withdrew, in words a person can act on.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.account")]
    #[pick(last)]
    pub struct SuspensionReason(pub String);

    /// The email address the account enrolled with.
    ///
    /// Recorded alongside the status so a device that never ran the
    /// enrollment still knows which address the activation link went to.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.account")]
    #[pick(last)]
    pub struct CustomerEmail(pub String);

    /// The account's provider: the UCAN access-service endpoint this
    /// account is a customer of.
    ///
    /// Named for the account's relationship, not the space's plumbing. A
    /// space has a *remote* (an `origin` its `main` tracks); the account
    /// has a *provider*, which is who serves those remotes and who
    /// `/provider/add` provisions consumers under. A space's remote
    /// normally points at this address, but the two are different facts
    /// about different subjects.
    ///
    /// A fact rather than a value re-derived per call site: the address
    /// used to come from the page (`https://{origin}/ucan/`, filled into
    /// a hidden form field) and from the signed account descriptor, so
    /// two paths could disagree about where a space syncs. The service
    /// names it in the registration receipt, so every attach path reads
    /// one answer, and a device that never ran the registration reads
    /// the same one through sync.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.account")]
    #[pick(last)]
    pub struct ProviderAddress(pub String);
    /// Where anything sealed for this account is addressed: the X25519
    /// public key as a `did:key:z6LS…` entity. Every device can seal to
    /// it; only a live passkey ceremony derives the private half and can
    /// open the result. Derived from the account secret, so rotation
    /// publishes a new one; cardinality-one because sealed rows name
    /// their own recipient and need no history here.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.account")]
    #[pick(last)]
    pub struct SealedInbox(pub Entity);
}

/// Attributes of a seed sealed to an account, in the account space. One
/// one row per principal; see [`crate::SecretPrincipal`].
pub mod custody {
    use super::{Attribute, Entity};

    /// Who can open a sealed message: the X25519 `did:key` the bytes were
    /// sealed to, as an entity.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.secret")]
    #[pick(last)]
    pub struct To(pub Entity);

    /// Who sealed a message, when that is known and worth recording.
    /// Optional: most sealing has no meaningful sender, and naming one
    /// would invent an author the seal does not bind.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.secret")]
    #[pick(last)]
    pub struct Sender(pub Entity);

    /// The sealed bytes of a message.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.secret")]
    #[pick(last)]
    pub struct Message(pub Vec<u8>);

    /// What a sealed principal is: `tonk:space` for a space's signing key,
    /// `tonk:invite` for an invite principal's.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.secret")]
    #[pick(last)]
    pub struct Kind(pub Entity);

    /// The message whose plaintext is a principal's ed25519 seed.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.secret")]
    #[pick(last)]
    pub struct Seed(pub Entity);
}

/// Attributes that describe a repository on its content branch, keyed by the
/// subject DID. They travel with the repository rather than belonging to one
/// profile or replica.
///
/// [`RepositoryName`]: crate::RepositoryName
/// [`RepositoryAgents`]: crate::RepositoryAgents
pub mod repo {
    use super::{Attribute, Entity};

    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.repo")]
    pub struct Name(pub String);

    /// A short description authored with the repository.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.repo")]
    pub struct Description(pub String);

    /// Markdown agent context carried by the repository subject.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.repo")]
    #[pick(last)]
    pub struct Agents(pub String);

    /// What kind of space the repository is, e.g. `case:agent` for an
    /// agent space. Absent on an ordinary space.
    ///
    /// An entity label rather than a flag, so a typo cannot silently
    /// read as a different kind and a second kind needs no new
    /// attribute.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.repo")]
    #[pick(last)]
    pub struct Kind(pub Entity);
}

/// Attributes on an agent space beyond its mark.
pub mod agent_space {
    use super::Attribute;

    /// Which LLM provider's apps the agent is for (`claude`, `chatgpt`):
    /// an agent is only offered again to an app of the same provider.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.agent-space")]
    #[pick(last)]
    pub struct Provider(pub String);
}

/// Attributes for the `agent/session` concept — one session key's
/// authorization to act for an agent space.
///
/// The fields of [`device`] under their own namespace: a concept's
/// identity is the attributes it reads, so sharing `xyz.tonk.device`
/// would make every session row a device link and the reverse.
///
/// [`AgentSession`]: crate::AgentSession
pub mod agent_session {
    use super::{Attribute, Entity};

    /// When the session was minted, unix seconds.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.agent-session")]
    #[pick(last)]
    pub struct CreatedAt(pub u64);

    /// Human label for the session — the client it was minted for,
    /// e.g. "Claude".
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.agent-session")]
    #[pick(last)]
    pub struct Title(pub String);

    /// Why the delegation exists, `case:agent-session`.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.agent-session")]
    #[pick(last)]
    pub struct Reason(pub Entity);
}

/// Attributes on the durable `tonk:authorization` concept — the
/// delegation chain a `tonk:invite` handler minted, keyed by the
/// membership DID it was issued to. The chain is a scoped capability,
/// not a secret, so it replicates like any fact. The matching private
/// seed lives on the overlay-only [`credential`] concept and is joined
/// into the invite URL by `tonk:invitation`.
pub mod authorization {
    use super::Attribute;

    /// The base58-encoded delegation chain — the `?access=` parameter of
    /// the invite URL the view assembles.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.authorization")]
    pub struct Proof(pub String);

    /// Legacy sync-endpoint URL suffix (`&remote=…`). Empty for invites
    /// minted since the endpoint moved into the delegation chain's signed
    /// `home.address` meta; the field stays because the seeded
    /// `tonk:authorization` concept requires it.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.authorization")]
    pub struct Remote(pub String);
}

/// Attributes on the `tonk:credential` concept — the private ed25519
/// seed of a membership principal, and the finished invite URL built
/// from it. Asserted only into the reactor's session overlay (never
/// replicated, never written to the branch tree), so the secret stays
/// out of storage. `tonk:invitation` joins it with [`authorization`] so
/// the share view can render the link.
pub mod credential {
    use super::Attribute;

    /// The base58-encoded ed25519 keypair seed — the `#` fragment of the
    /// invite URL.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.credential")]
    pub struct Seed(pub String);

    /// The complete invite URL, assembled by the mint handler and
    /// shortened when the shortcut service answers.
    ///
    /// Secret-bearing: the seed rides in its `#` fragment. It belongs on
    /// this concept precisely because this concept is overlay-only, so
    /// the URL inherits the same never-replicated guarantee as [`Seed`]
    /// rather than needing one of its own.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.credential")]
    #[pick(last)]
    pub struct Link(pub String);
}

/// Attributes on the overlay-only `tonk:share/blocked` fact — why a share
/// click could not mint an invite. Keyed on the space's subject entity, the
/// same entity [`crate::command::Credential`] is keyed by, so the share
/// control reads both off one subject.
///
/// Overlay-only, so it is session-scoped and never replicated: a refusal is
/// this device's answer to this click, not a property of the space.
/// Attributes on the per-space invite state the share control renders.
///
/// One row per space, replaced as the state moves. Overlay-only: the
/// url carries a secret seed in its fragment, and the row is a
/// per-session view of an in-flight request rather than a durable
/// record. The durable record of a *minted* invite is
/// [`crate::Invitation`], keyed on the delegation CID — a different
/// thing that happens to share the noun.
pub mod invite {
    use super::Attribute;
    use dialog_corpus::Entity;

    /// Where this space's invite has got to.
    ///
    /// An entity, not a string: a string is a poor discriminator, and
    /// this follows [`crate::domain::replica::Status`]
    /// (`tonk:blank` / `tonk:initialized`). One of
    /// `invite:requested`, `invite:granted`, `invite:suspended`,
    /// `invite:unshareable`.
    ///
    /// A denial IS a status — there is no separate reason field. Two
    /// fields would encode one fact and make illegal states
    /// representable (granted-with-a-reason, denied-without-one).
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.invite")]
    #[pick(last)]
    pub struct Status(pub Entity);

    /// The finished invite URL, present only once granted.
    ///
    /// Optional, so one row covers every state without a sentinel: a
    /// request in flight simply has no url yet.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.invite")]
    #[pick(last)]
    pub struct Url(pub String);
}

pub mod share {
    use super::Attribute;

    /// The refusal class: `not-synced` | `unshareable-remote` |
    /// `attach-failed`. Only `not-synced` is repairable by attaching a
    /// remote, so it is the only one that offers the prompt.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.share")]
    #[pick(last)]
    pub struct Blocked(pub String);

    /// The sentence shown to the user.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.share")]
    #[pick(last)]
    pub struct Detail(pub String);

    /// The timestamp of the command this refusal answers, echoed back from
    /// the transient that triggered it.
    ///
    /// Load-bearing. The fact is cardinality-one on the subject, so it
    /// lingers in the overlay and replays on every resubscribe; the share
    /// control acts only on a refusal whose timestamp matches the click it
    /// is currently holding a clipboard write for, and ignores every other
    /// frame. That is what makes the fact safe to leave in place instead of
    /// retracting it on the next success.
    #[derive(Attribute, Clone, PartialEq, PartialOrd)]
    #[domain("xyz.tonk.share")]
    #[pick(last)]
    pub struct Time(pub f64);
}

/// Attributes on the overlay-only `tonk:join/status` concept — the state
/// of an in-flight join attempt at the fixed `tonk:join/status` entity.
/// On success the whole fact is retracted and the durable space record is
/// asserted instead; a failure leaves `status: failed` (+ `reason`/`kind`)
/// in the overlay, session-scoped and never replicated.
pub mod join {
    use super::{Attribute, Entity};

    /// The attempt's state: `tonk:pending` while claiming, `tonk:failed`
    /// on error. (Success retracts the fact rather than setting a value.)
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.join")]
    pub struct Status(pub Entity);

    /// A human-readable failure message, set only when `status: failed`.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.join")]
    pub struct Reason(pub String);

    /// The failure class: `malformed` | `audience-mismatch` | `claim-failed`.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.join")]
    pub struct Kind(pub String);
}

/// Attributes that live on [`Branch`] entities (and
/// [`TrackingBranch`], which extends `Branch`).
///
/// [`Branch`]: crate::Branch
/// [`TrackingBranch`]: crate::TrackingBranch
pub mod branch {
    use super::{Attribute, Entity};

    /// Ownership attribute on branch records written before the
    /// `branch/replica` rename. Kept for reading existing mount records.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.branch")]
    pub struct Origin(pub Entity);

    /// The branch's name on its replica. Tonk's own spelling for the
    /// same reason as `replica::Subject`: `dialog.branch/*` is reserved
    /// for dialog's own rows. The entity is dialog's derivation, so a
    /// branch tonk records on `meta` is the entity dialog surfaces.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.branch")]
    pub struct Name(pub String);

    /// The replica the branch lives on.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.branch")]
    pub struct Replica(pub Entity);

    /// The upstream branch a local branch is tracking. Direction-
    /// explicit counterpart to [`Origin`]: asserting
    /// `local -upstream-> remote_branch` records that the local
    /// branch tracks the remote branch.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.branch")]
    pub struct Upstream(pub Entity);
}

/// Attributes that live on [`Membership`] entities only.
///
/// [`Membership`]: crate::Membership
pub mod membership {
    use super::{Attribute, Entity};

    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.membership")]
    pub struct Subject(pub Entity);

    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.membership")]
    pub struct Member(pub Entity);

    /// The invitation a membership was claimed through — the
    /// [`InvitedVia`] stamp's payload.
    ///
    /// [`InvitedVia`]: crate::InvitedVia
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.membership")]
    pub struct Invitation(pub Entity);

    /// The member's role in the space — `tonk:founder` for the
    /// creator, `tonk:member` for everyone who joined via an invite.
    /// The [`MemberRole`] stamp's payload. Cardinality one — a member
    /// has a single role, and the join path is first-wins so a founder
    /// who reclaims their own invite is never demoted.
    ///
    /// [`MemberRole`]: crate::MemberRole
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.membership")]
    #[pick(last)]
    pub struct Role(pub Entity);

    /// A member's self-asserted display name for the repository —
    /// the [`MemberName`] stamp's payload.
    ///
    /// [`MemberName`]: crate::MemberName
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.membership")]
    pub struct Name(pub String);
}

/// Attributes of a [`Transplant`] — an existing space's history
/// re-rooted under a fresh subject, typically because the old subject's
/// keys were lost.
///
/// [`Transplant`]: crate::Transplant
pub mod transplant {
    use super::{Attribute, Entity};

    /// The subject the history was adopted from, as its DID entity —
    /// the same form membership and directory rows use, so the scar
    /// joins against facts still anchored on the origin subject.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.transplant")]
    #[pick(last)]
    pub struct Origin(pub Entity);

    /// The origin's last published head record, byte-exact. The record
    /// is operator-signed, so the endpoint of the adopted history stays
    /// verifiable after the origin's own stores are gone.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.transplant")]
    #[pick(last)]
    pub struct Revision(pub Vec<u8>);

    /// The tree root the transplant adopted.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.transplant")]
    #[pick(last)]
    pub struct Tree(pub String);
}

/// Attributes that live on [`Invitation`] entities only.
///
/// [`Invitation`]: crate::Invitation
pub mod invitation {
    use super::{Attribute, Entity};

    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.invitation")]
    pub struct Subject(pub Entity);

    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.invitation")]
    pub struct Inviter(pub Entity);

    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.invitation")]
    pub struct Audience(pub Entity);
}

/// Operational metadata attached to an [`Invitation`](crate::Invitation)
/// without changing the backward-readable invitation record.
pub mod invitation_execution {
    use super::Attribute;

    /// Stable audience mode: `open` or `scoped`.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.invitation-execution")]
    pub struct Kind(pub String);

    /// When the invitation was minted, unix milliseconds.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.invitation-execution")]
    #[pick(last)]
    pub struct MintedAt(pub u64);

    /// Where the invitation lists among its space's links, unix
    /// milliseconds: the place of the link it replaced.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.invitation-execution")]
    #[pick(last)]
    pub struct ListedAt(pub u64);
}

/// Attributes that live on [`Remote`] entities only.
///
/// [`Remote`]: crate::Remote
pub mod remote {
    use super::{Attribute, Entity, SiteAddress};

    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.remote")]
    pub struct Name(pub String);

    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.remote")]
    pub struct Origin(pub Entity);

    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.remote")]
    pub struct Subject(pub Entity);

    /// Serialized [`SiteAddress`] bytes — the opaque payload a
    /// remote uses to locate a peer.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.remote")]
    pub struct Address(pub Vec<u8>);

    impl Address {
        /// Encode a [`SiteAddress`] as dag-cbor bytes.
        pub fn encode(address: &SiteAddress) -> Self {
            let bytes = serde_ipld_dagcbor::to_vec(address)
                .expect("SiteAddress is serde-serializable and dag-cbor-compatible");
            Self(bytes)
        }

        /// Decode the stored dag-cbor bytes back into a
        /// [`SiteAddress`].
        pub fn decode(
            &self,
        ) -> Result<SiteAddress, serde_ipld_dagcbor::DecodeError<std::convert::Infallible>>
        {
            serde_ipld_dagcbor::from_slice(&self.0)
        }
    }
}

/// Operational metadata attached to a [`Remote`](crate::Remote) without
/// changing the backward-readable remote record.
pub mod remote_execution {
    use super::Attribute;

    /// Explicit endpoint that accepts immutable revocation artifacts.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.remote-execution")]
    pub struct RevocationUrl(pub String);
}

/// Separate transient agent-handoff command and response attributes.
pub mod agent_handoff {
    use super::{Attribute, Entity};
    /// Timestamp of the request.
    #[derive(Attribute, Clone, PartialEq, PartialOrd)]
    #[domain("xyz.tonk.agent-handoff")]
    pub struct Time(pub f64);
    /// Ready marker or a user-facing pending/failure explanation.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.agent-handoff")]
    pub struct Status(pub String);
    /// Scoped invitation URL, present only while ready in the session overlay.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.agent-handoff")]
    pub struct Link(pub String);
    /// Account whose passkey must authorize the waiting CLI.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.agent-handoff")]
    pub struct Account(pub Entity);
}

/// Email invitation command and outcome vocabulary.
pub mod send_email_invitation {
    use super::Entity;
    use dialog_query::Attribute;
    /// Id of this email invitation operation.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.send-email-invitation")]
    pub struct Id(pub String);
    /// Email of this email invitation operation.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.send-email-invitation")]
    pub struct Email(pub String);
    /// Space of this email invitation operation.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.send-email-invitation")]
    pub struct Space(pub Entity);
    /// Account of this email invitation operation.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.send-email-invitation")]
    pub struct Account(pub Entity);
}

/// Email invitation command and outcome vocabulary.
pub mod claim_email_invitation {
    use super::Entity;
    use dialog_query::Attribute;
    /// Id of this email invitation operation.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.claim-email-invitation")]
    pub struct Id(pub String);
    /// Account of this email invitation operation.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.claim-email-invitation")]
    pub struct Account(pub Entity);
}

/// Email invitation command and outcome vocabulary.
pub mod email_invitation_status {
    use dialog_query::Attribute;
    /// State of this email invitation operation.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.email-invitation-status")]
    pub struct State(pub String);
    /// Message of this email invitation operation.
    #[derive(Attribute, Clone, PartialEq, Eq, PartialOrd, Ord)]
    #[domain("xyz.tonk.email-invitation-status")]
    pub struct Message(pub String);
}
