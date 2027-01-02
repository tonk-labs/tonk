// The `#[derive(Concept)]` macro generates helper types without doc comments;
// suppress `missing_docs` here.
#![allow(missing_docs)]

//! The commands the worker answers, and the concepts it keeps of them.
//!
//! A command is one record on one relation, sent in the `channel:` layer for
//! one tick: `(:space/create! {:name "Garden"})`. The library declares it, and
//! here it is a type, so that a handler gets its members by name. All of them
//! are in one list ([`commands`]): what a command is called, what it holds
//! and whether an agent's document may send it are said once, and the worker's
//! registrations, its guard and the checks against the library read that.
//!
//! What a handler does lives in `tonk-worker`.

use dialog_capability::Command;
use dialog_corpus::{
    Cardinality, Changes, Composite, Entity, Fact, Statement as _, Update as _, Value,
};
use dialog_query::Concept;
use dialog_repository::channel_layer;
use serde_json::{Map, Value as Json, json};
use tonk_worker_api::{Invocation, InvokeRequest};

/// Whether a document a hosted agent writes may send a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FromAgents {
    /// As any other write.
    Runs,
    /// Once the person said yes: it changes who may use a space or what the
    /// space is called.
    Asks,
    /// No: an agent has no such command.
    Never,
}

/// What a command's member may hold.
pub trait Member: Sized {
    /// Its type, as the library declares it.
    const KIND: &'static str;
    /// Whether a command may leave it out.
    const OPTIONAL: bool = false;

    /// The member from what the record holds under its name.
    fn read(held: Option<Value>) -> Option<Self>;

    /// The member as a record holds it.
    fn value(&self) -> Option<Value>;

    /// The member as a page's script has it.
    fn json(&self) -> Json;
}

macro_rules! member {
    ($rust:ty, $kind:literal, $read:expr, $value:expr, $json:expr) => {
        impl Member for $rust {
            const KIND: &'static str = $kind;

            fn read(held: Option<Value>) -> Option<Self> {
                let read: fn(Value) -> Option<Self> = $read;
                read(held?)
            }

            fn value(&self) -> Option<Value> {
                let value: fn(&Self) -> Value = $value;
                Some(value(self))
            }

            fn json(&self) -> Json {
                let json: fn(&Self) -> Json = $json;
                json(self)
            }
        }
    };
}

member!(
    String,
    "text",
    |held| match held {
        Value::String(text) => Some(text),
        _ => None,
    },
    |text| Value::String(text.clone()),
    |text| json!(text)
);
member!(
    Entity,
    "entity",
    |held| match held {
        Value::Entity(entity) => Some(entity),
        _ => None,
    },
    |entity| Value::Entity(entity.clone()),
    |entity| json!(entity.to_string())
);
member!(
    f64,
    "float",
    |held| match held {
        Value::Float(number) => Some(number),
        Value::UnsignedInt(number) => Some(number as f64),
        Value::SignedInt(number) => Some(number as f64),
        _ => None,
    },
    |number| Value::Float(*number),
    |number| json!(number)
);
member!(
    u64,
    "natural",
    |held| match held {
        Value::UnsignedInt(number) => number.try_into().ok(),
        _ => None,
    },
    |number| Value::UnsignedInt((*number).into()),
    |number| json!(number)
);
member!(
    bool,
    "boolean",
    |held| match held {
        Value::Boolean(held) => Some(held),
        _ => None,
    },
    |held| Value::Boolean(*held),
    |held| json!(held)
);

impl<T: Member> Member for Option<T> {
    const KIND: &'static str = T::KIND;
    const OPTIONAL: bool = true;

    fn read(held: Option<Value>) -> Option<Self> {
        match held {
            None => Some(None),
            held => T::read(held).map(Some),
        }
    }

    fn value(&self) -> Option<Value> {
        self.as_ref().and_then(T::value)
    }

    fn json(&self) -> Json {
        self.as_ref().map_or(Json::Null, T::json)
    }
}

/// A member as a command declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    /// Its name.
    pub name: String,
    /// Its type, as the library writes it.
    pub kind: &'static str,
    /// Whether it may be left out.
    pub optional: bool,
}

/// One entry of the list: a command by what is said of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The relation its record is sent on.
    pub relation: &'static str,
    /// Whether an agent's document may send it.
    pub agents: FromAgents,
    /// What its record holds.
    pub members: Vec<Declared>,
}

impl Entry {
    /// What a person calls it: `:space/create`.
    pub fn name(&self) -> String {
        name(self.relation)
    }
}

/// A command as a type: the record on [`RELATION`](Self::RELATION).
pub trait Sent: Sized {
    /// The relation its record is sent on.
    const RELATION: &'static str;

    /// Its entry in the list.
    fn entry() -> Entry;

    /// The command `this` sent as `record`, or why it is none.
    fn read(this: Entity, record: &Composite) -> Result<Self, String>;

    /// Its entity.
    fn this(&self) -> &Entity;

    /// Its members, those left out aside.
    fn members(&self) -> Vec<(String, Value)>;

    /// Its members as a page's script has them.
    fn json(&self) -> Map<String, Json>;

    /// What a person calls it: `:space/create`.
    fn name() -> String {
        name(Self::RELATION)
    }

    /// The command among the `rows` that landed for one entity, or why they
    /// are none.
    fn landed(rows: &[Fact]) -> Result<Self, String> {
        let mut sent = rows.iter().filter(|row| row.the.as_str() == Self::RELATION);
        match (sent.next().map(|row| (&row.of, &row.is)), sent.next()) {
            (Some((this, Value::Composite(record))), None) => Self::read(this.clone(), record),
            _ => Err(format!("`{}` is sent as one record", Self::name())),
        }
    }

    /// Send it: its record, among the `channel:` share of `changes`.
    fn send(&self, changes: &mut Changes) {
        let members = self.members().into_iter();
        let members = members.map(|(name, value)| (Value::String(name), value));
        associate(
            changes,
            Self::RELATION,
            self.this().clone(),
            members.collect(),
        );
    }

    /// The body of `/transact` that sends it, by the name its branch declares.
    fn request(&self) -> InvokeRequest {
        let mut record = self.json();
        record.retain(|_, value| !value.is_null());
        InvokeRequest {
            invoke: Invocation {
                command: Self::name(),
                record,
                this: self.this().to_string(),
                followed_at: None,
            },
        }
    }
}

/// The body of `/transact` that sends `command` with what `record` holds, as a
/// command of its own. A member that is `null` is left out.
pub fn request(command: &str, record: Json) -> Json {
    let Json::Object(record) = record else {
        unreachable!("a command's record is an object")
    };
    let this = Entity::new().expect("a fresh entity").to_string();
    json!({ "invoke": { "command": command, "record": record, "this": this } })
}

/// The rows that send `invocation`, by the list alone: for a branch that has no
/// library to say what the command holds.
pub fn sent(invocation: &Invocation) -> Result<Changes, String> {
    let command = &invocation.command;
    let entry = commands()
        .into_iter()
        .find(|entry| entry.name() == *command);
    let entry = entry.ok_or_else(|| format!("no command `{command}` is known here"))?;
    let this = invocation.this.parse::<Entity>();
    let this =
        this.map_err(|_| format!("`{}` is no entity to send a command as", invocation.this))?;
    let mut given = invocation.record.clone();
    given.retain(|_, value| !value.is_null());
    let mut record = Vec::new();
    for Declared {
        name,
        kind,
        optional,
    } in entry.members
    {
        let value = match given.remove(&name) {
            Some(value) => typed(kind, &value),
            None if optional => continue,
            None => None,
        };
        let value = value.ok_or_else(|| format!("`{command}` needs its `:{name}`, {kind}"))?;
        record.push((Value::String(name), value));
    }
    if let Some(name) = given.keys().next() {
        return Err(format!("`{command}` has no member `:{name}`"));
    }
    let mut changes = Changes::new();
    associate(&mut changes, entry.relation, this, record);
    Ok(changes)
}

/// `value` as a member of the type `kind` holds it.
fn typed(kind: &str, value: &Json) -> Option<Value> {
    Some(match kind {
        "text" => Value::String(value.as_str()?.to_string()),
        "entity" => Value::Entity(value.as_str()?.parse().ok()?),
        "float" => Value::Float(value.as_f64()?),
        "natural" => Value::UnsignedInt(value.as_u64()?.into()),
        "boolean" => Value::Boolean(value.as_bool()?),
        _ => return None,
    })
}

/// Write the command `this` on `relation`, for the tick of the `channel:`
/// layer the rest of it is sent in.
fn associate(changes: &mut Changes, relation: &str, this: Entity, record: Vec<(Value, Value)>) {
    let record = Composite::map(record).expect("a command's members are scalars");
    let relation = relation.parse().expect("a command's relation parses");
    let mut sent = Changes::new();
    sent.associate(relation, this, Value::Composite(record), Cardinality::Many);
    sent.at(channel_layer()).assert(changes);
}

/// What a person calls the command of `relation`: `:space/create` for
/// `xyz.tonk.space/create`, `:tonk/join` for `xyz.tonk/join`.
fn name(relation: &str) -> String {
    let (domain, name) = relation.split_once('/').unwrap_or((relation, ""));
    let domain = domain.rsplit('.').next().unwrap_or(domain);
    format!(":{domain}/{name}")
}

/// The name a member has in a record: `copy-from` for `copy_from`.
fn member(field: &str) -> String {
    field.replace('_', "-")
}

/// What `record` holds under `name`.
fn held(record: &Composite, name: &str) -> Option<Value> {
    record.first(&Value::String(name.to_string()))
}

macro_rules! commands {
    ($($(#[$doc:meta])* $relation:literal, $agents:ident => $name:ident {
        $($(#[$about:meta])* $field:ident: $kind:ty,)*
    })*) => {
        $(
            $(#[$doc])*
            #[derive(Clone, PartialEq)]
            pub struct $name {
                /// The command's own entity, fresh for each one sent.
                pub this: Entity,
                $($(#[$about])* pub $field: $kind,)*
            }

            impl Sent for $name {
                const RELATION: &'static str = $relation;

                fn entry() -> Entry {
                    Entry {
                        relation: $relation,
                        agents: FromAgents::$agents,
                        members: vec![$(Declared {
                            name: member(stringify!($field)),
                            kind: <$kind as Member>::KIND,
                            optional: <$kind as Member>::OPTIONAL,
                        },)*],
                    }
                }

                fn read(this: Entity, record: &Composite) -> Result<Self, String> {
                    $(
                        let name = member(stringify!($field));
                        let Some($field) = <$kind as Member>::read(held(record, &name)) else {
                            let (command, kind) = (Self::name(), <$kind as Member>::KIND);
                            return Err(format!("`{command}` needs its `:{name}`, {kind}"));
                        };
                    )*
                    Ok(Self { this, $($field,)* })
                }

                fn this(&self) -> &Entity {
                    &self.this
                }

                fn members(&self) -> Vec<(String, Value)> {
                    let members = [$((stringify!($field), self.$field.value()),)*];
                    let held = members.into_iter();
                    held.filter_map(|(name, value)| Some((member(name), value?))).collect()
                }

                fn json(&self) -> Map<String, Json> {
                    let members = [$((stringify!($field), self.$field.json()),)*];
                    members.into_iter().map(|(name, value)| (member(name), value)).collect()
                }
            }

            impl Command for $name {
                type Input = Self;
                type Output = crate::invocation::Outcome;
            }

            /// Without its members: an invite's address holds a key, and what
            /// is printed may be logged.
            impl std::fmt::Debug for $name {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    write!(f, "{} {}", <Self as Sent>::name(), self.this)
                }
            }
        )*

        /// Every command there is.
        pub fn commands() -> Vec<Entry> {
            vec![$($name::entry(),)*]
        }
    };
}

commands! {
    /// `:tonk/delete-account`: purge the account from every service and
    /// this device.
    ///
    /// Dispatched from the hub's settings page after the person retyped
    /// the account address. The worker checks the address, asks the page
    /// for the account's passkey, signs `/void/customer/purge` with the
    /// recovered root, and reports through [`crate::CeremonyStatus`].
    "xyz.tonk/delete-account", Never =>
    DeleteAccount {
        /// The account address, typed again.
        email: String,
    }

    /// `:tonk/authorize-device`: delegate the account to a waiting process.
    ///
    /// The CLI opens `/settings/link?audience=&callback=&name=` and waits on
    /// `callback`; the hub shows what is asking and, on approval, asserts
    /// this. The worker asks the page for the passkey, mints the
    /// `account -> device` grant with the recovered root, and sends the
    /// page to the callback with the grant.
    "xyz.tonk/authorize-device", Never =>
    AuthorizeDevice {
        /// The device to delegate to.
        audience: String,
        /// The waiting process's callback address, base58.
        callback: String,
        /// The name the waiting process gave itself.
        name: String,
        /// The one account the waiting process takes; empty where it named none.
        expected_account: String,
    }

    /// `:tonk/add-passkey`: seal the account under a second passkey.
    ///
    /// The worker asks the page for both ceremonies — the passkey that
    /// holds the account, and the new one — and re-seals the secret.
    "xyz.tonk/add-passkey", Never =>
    AddPasskey {
        /// The account to add a passkey to.
        account: Entity,
    }

    /// `:tonk/add-recovery-phrase`: seal the account under a recovery phrase.
    ///
    /// The page has already generated the phrase, shown its words and had
    /// them confirmed; it holds them in memory only. The worker refuses an
    /// account that is not active or already has a phrase, then asks the
    /// page to assert the passkey and hand over the phrase with it.
    "xyz.tonk/add-recovery-phrase", Never =>
    AddRecoveryPhrase {
        /// The account to set the phrase up for.
        account: Entity,
    }

    /// Ask whether an address is already registered, so the form can route
    /// before anyone runs a ceremony.
    ///
    /// Answers on the overlay as [`crate::EmailStatus`], not in a response
    /// body: the form subscribes to that row and renders the branch it
    /// names. Asserted as the user types, which is why the answer is
    /// overlay-only.
    ///
    /// Creating an account with an address that already has one runs the
    /// whole WebAuthn ceremony and fails at the end, leaving an orphan
    /// passkey in the authenticator. Asking first is what avoids that.
    "xyz.tonk/check-email", Never =>
    CheckEmail {
        /// The address to look up.
        email: String,
    }

    /// Create the account for an address, once [`CheckEmail`] said it is free.
    "xyz.tonk/register-account", Never =>
    RegisterAccount {
        /// The address to register.
        email: String,
    }

    /// Register this profile's account as a customer of the access service.
    ///
    /// A command rather than a request: the outcome is the `AccountCustomer`
    /// fact, which every device on the account reads and every tab showing
    /// registration state already subscribes to. A caller that used to await
    /// a receipt watches that fact instead, which is also what lets a
    /// confirmation performed elsewhere reach a waiting screen.
    ///
    /// Idempotent by the service's own rule: enrolling an account that is
    /// still awaiting activation resends its link, and one already active is
    /// answered as active rather than refused.
    "xyz.tonk/enroll", Never =>
    EnrollCustomer {
        /// The address to enroll. Empty means the account's recorded one, which is
        /// what the login and resend paths want.
        email: String,
    }

    /// Ask the access service to mail this account's activation link again.
    ///
    /// No address and no ceremony: the enrollment's rows stand at the
    /// service, so the only thing left is the mail, and the worker signs the
    /// self-subjected `/customer/resend` invocation with its own device key.
    /// Deliberately NOT a re-enrollment — that path runs a passkey ceremony
    /// the person waiting on an email never asked for.
    "xyz.tonk.account/resend-activation", Never =>
    ResendActivation {
        /// When it was pressed, so a second press is a new command.
        at: u64,
    }

    /// `:tonk/sign-in-via`: sign this browser in through another deployment.
    ///
    /// The browser-side `tonk account login --via`: the worker sends the page
    /// to `<via>/settings/link` asking for an `account -> device` grant for
    /// this profile, with this deployment's `/settings/link` as the callback.
    /// The person approves there with the passkey that deployment holds.
    "xyz.tonk/sign-in-via", Never =>
    SignInVia {
        /// The deployment holding the account, as an origin.
        via: String,
    }

    /// `:tonk/finish-sign-in-via`: install the grant the other deployment
    /// approved for this browser.
    ///
    /// Dispatched by the settings page when it loads on the callback the
    /// approval came back to. The worker checks the answer belongs to the
    /// request this profile made, installs the grant as this profile's
    /// account root, attaches the account where the grant says it syncs, and
    /// reports through [`crate::CeremonyStatus`].
    "xyz.tonk/finish-sign-in-via", Never =>
    FinishSignInVia {
        /// The callback address, fragment included.
        url: String,
    }

    /// Rotate onto a fresh profile and open the account ceremony on it.
    ///
    /// Adding an account IS the regular signup, run for a profile that has
    /// none. The worker does the rotation; the ceremony itself is a top-page
    /// dialog with a passkey prompt, which the worker asks the originating
    /// page to raise.
    "xyz.tonk/add-profile", Never =>
    AddProfile {
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Make another profile on this browser the active one.
    ///
    /// It names the profile's storage handle, since the profile being switched
    /// to has branches the page asking cannot reach.
    "xyz.tonk/switch-profile", Never =>
    SwitchProfile {
        /// The storage handle of the profile to make active.
        handle: String,
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Sign this device out of the account on the active branch.
    ///
    /// Dispatched from the settings page. The handler withdraws the device's
    /// authority, disconnects, and moves onto an empty branch, retaining the
    /// account's branch for a later sign-in; the originating tab is then
    /// reloaded onto the fresh branch.
    "xyz.tonk/sign-out", Never =>
    SignOut {
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Rename the signed-in member (set their display name).
    ///
    /// The handler keeps the name on the profile's branch and stamps it on the
    /// member's row of the space it was sent from.
    "xyz.tonk.profile/rename", Never =>
    ProfileRename {
        /// The new display name.
        name: String,
    }

    /// Create a space.
    ///
    /// The handler records the replica (`status: blank`) so the hub shows it
    /// installing, then creates the repository, puts the library in it, flips the
    /// status to `initialized`, and takes who asked into it.
    "xyz.tonk.space/create", Never =>
    CreateSpace {
        /// The space's local name. `Untitled` where nobody was asked for one: the
        /// handler makes it unique among the names there are ("Untitled 2").
        name: String,
        /// `"false"` stays where it is; anything else opens the space.
        open: Option<String>,
        /// What the space is for.
        description: Option<String>,
        /// The space whose main branch to copy into the new one.
        copy_from: Option<Entity>,
        /// The template to start from: a catalog's address with the template's
        /// name after a `#`.
        template: Option<String>,
        /// The document to start from, by its address.
        seed: Option<String>,
        /// The server the space syncs with, where it isn't the account's.
        remote: Option<String>,
    }

    /// Remove a space from this device: its replica's record on the profile's
    /// branch, its place in the reactor and in sync, and its local storage.
    ///
    /// Only this device's: a synced space can be joined again by an invite, and
    /// what is on the server stays. An owned hosted space does not send this:
    /// `<space-remove>` goes through the reviewed deletion instead.
    "xyz.tonk.space/remove", Never =>
    RemoveSpace {
        /// The space to remove, by its subject.
        subject: Entity,
    }

    /// Pull a space this account has and this device does not.
    ///
    /// It names its space: the row it is sent from is on the profile's branch,
    /// and the space is the very one this device has no replica of.
    "xyz.tonk.space/replicate", Never =>
    ReplicateSpace {
        /// The space, by its subject.
        space: Entity,
    }

    /// `space/prepare`: read what a new space starts with, because one is about
    /// to be made: the Hub sends it as the form for a space opens. It writes
    /// nothing, and a create that comes before it is done waits for it.
    "xyz.tonk.space/prepare", Never =>
    PrepareSpace {
        /// When the form opened, so each time it does is a new command.
        at: u64,
    }

    /// `space/create-branch`: give a space a branch it does not have yet.
    ///
    /// Fired from the panel the space chrome shows when a page asks for a
    /// branch the space lacks (`/space/{branch}@{did}`). The worker's handler
    /// starts the branch from the same-named branch on the space's remote when
    /// there is one, else from `base` (`main` as it is now, or the standard
    /// library alone), and has it track that remote branch when the space has a
    /// remote. Only the profile branch may fire it.
    "xyz.tonk.space/create-branch", Never =>
    CreateBranch {
        /// The space to make the branch in, by its subject.
        space: String,
        /// The new branch's name.
        name: String,
        /// What it starts from, when the remote has no such branch.
        base: String,
        /// The tab's site that asked.
        site: Entity,
    }

    /// Attach a sync remote to a space there is, and then mint an invite, where
    /// asked to.
    "xyz.tonk/enable-sync", Never =>
    EnableSync {
        /// The space to attach it to.
        space: Entity,
        /// When it was asked, so asking again is a new command.
        time: f64,
        /// The server to attach; left out, wherever this account syncs.
        remote: Option<String>,
        /// Whether to mint an invite once attached.
        share: Option<bool>,
    }

    /// Pause a space's sync, or resume it.
    ///
    /// The handler reads the replica's own `auto-sync` preference and flips it.
    /// It names its space, so the bar needs nothing from the space's own branch.
    "xyz.tonk/pause-sync", Never =>
    PauseSync {
        /// The space, by its subject.
        space: Entity,
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Ask whether a newer seed is waiting for a space.
    ///
    /// The handler fetches the space's seed, compares it with what the space
    /// runs, and writes the answer in the session, so that a view can offer the
    /// update and nothing about this device is replicated.
    "xyz.tonk/check-update", Never =>
    CheckUpdate {
        /// The space, by its subject.
        space: Entity,
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Mint an invite to a space: a membership keypair, a delegation of the
    /// space's access to it, and the private seed in the session.
    "xyz.tonk/invite", Asks =>
    Invite {
        /// The space, where it isn't the one this was sent from. The bar is on no
        /// space's branch and names it; a space's own share form need not.
        space: Option<Entity>,
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Drop a space's invite row once its link has reached the clipboard.
    ///
    /// [`InviteState`] is a per-session view of one share click, and its url
    /// carries the membership seed in its fragment. Once the clipboard has
    /// the link the row has done its job, so it is evicted rather than left
    /// subscribable for the rest of the session.
    "xyz.tonk/forget-invite", Never =>
    ForgetInvite {
        /// The space, by its subject.
        space: Entity,
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Ask for an agent's invitation to a space, the session's own where it has
    /// one already.
    "xyz.tonk/agent-handoff", Never =>
    AgentHandoff {
        /// The space, where it isn't the one this was sent from.
        space: Option<Entity>,
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Make another agent's invitation, beside the one the session has.
    "xyz.tonk/new-agent-invite", Never =>
    NewAgentInvite {
        /// The space, where it isn't the one this was sent from.
        space: Option<Entity>,
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Redeem an invite URL and join its space.
    ///
    /// Sent by the join page's element, which reads the page's address: the
    /// service worker cannot see the fragment, where an open invite's seed is.
    /// The handler claims the invite and drives [`JoinStatus`].
    "xyz.tonk/join", Never =>
    Join {
        /// The complete invite URL, fragment included.
        url: String,
    }

    /// Promote a member of a space to admin.
    ///
    /// Dispatched by the FAB's roster after the page minted the admin hop
    /// under the passkey: the guest asks the outer page to delegate `/` on
    /// the space to the member's account, and the page answers with the hop
    /// signed by the promoter's account root. The worker's handler proves the
    /// promoter's own `/` chain from the space db, appends the hop, checks it
    /// is the one asked for, retains the chain beside the invites, and stamps
    /// `MemberRole::admin`. No device key sits in the admin chain, so signing
    /// a device out never takes the admins it promoted with it.
    ///
    /// Routeless like `:tonk/pause-sync`: the command names its `space` rather
    /// than firing on it, so the FAB needs nothing seeded per space.
    "xyz.tonk.member/promote", Never =>
    PromoteMember {
        /// The member's own DID, which the membership is kept under.
        member: Entity,
        /// The space the promotion is in.
        space: Entity,
        /// The hop `promoter-account -> member` the page minted, base58.
        chain: String,
    }

    /// Revoke a member's access to a space.
    ///
    /// Asserted transiently by the roster row's expel control; the handler
    /// revokes the hop that admits the member under the remover's own `/`
    /// chain, records it at the space's access service, and retracts the
    /// member's roster rows. The service refuses a revocation minted under a
    /// member's `/use` chain, so holding the space is what lets this take
    /// effect, not the role fact.
    "xyz.tonk.member/expel", Asks =>
    ExpelMember {
        /// The member's own DID, which the membership is kept under.
        member: Entity,
    }

    /// Rename a space.
    ///
    /// It names its space, so it works the same from the hub, the bar and the
    /// space itself.
    "xyz.tonk/rename-repository", Asks =>
    RenameRepository {
        /// The space to rename.
        space: Entity,
        /// Its new name.
        name: String,
    }

    /// Make a space readable by anyone.
    ///
    /// Delegates `/use/get` on the space to the public principal, records it
    /// as an invitation of kind `public`, and leaves the chain in the space as
    /// that principal's ticket, so the space's bare address opens it for
    /// whoever visits. Only someone holding `/` on the space may, since only
    /// they could take it back.
    ///
    /// Routeless like `:tonk/pause-sync`: the command names its `space`.
    "xyz.tonk.space/publish", Never =>
    PublishSpace {
        /// The space, by its subject.
        space: Entity,
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Make a published space private again: take its public ticket back so
    /// the next visitor finds none, and revoke the delegation so a reader who
    /// already claimed it stops reading.
    "xyz.tonk.space/unpublish", Never =>
    UnpublishSpace {
        /// The space, by its subject.
        space: Entity,
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Let one of this account's agents read and write a space.
    ///
    /// Delegates the space to the agent space's DID and keeps the chains in
    /// the agent space, with a directory entry naming the space, which is
    /// where the hosted agent lists what it can reach. Nothing is handed to
    /// anyone: the agent finds the space the next time it lists its spaces.
    ///
    /// Routeless like `space/publish`: the command names its `space`.
    "xyz.tonk.space/invite-agent", Never =>
    InviteAgent {
        /// The agent space, by its subject.
        agent: Entity,
        /// The space to let it into.
        space: Entity,
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Grant a hosted agent an explicit level of access to a space.
    "xyz.tonk.agent/grant-access", Never =>
    GrantAgentAccess {
        /// The agent space, by its subject.
        agent: Entity,
        /// The space to let it into.
        space: Entity,
        /// `read`, `write` or `share`.
        access: String,
    }

    /// Let the account registered under an email address read and write a
    /// space.
    ///
    /// Resolves the address to the account's DID at the access service, the
    /// way signing in does, delegates the space to that DID as a scoped
    /// invite, and leaves the chain in the space as that account's ticket.
    /// Opening the space's address on any device of that account claims it.
    ///
    /// Routeless like `space/publish`: the command names its `space`.
    "xyz.tonk.space/invite-email", Never =>
    InviteByEmail {
        /// The address the account is registered under.
        email: String,
        /// The space to let it into.
        space: Entity,
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Mail an invitation to a space. Its outcome is kept on this command's own
    /// entity ([`EmailInvitationStatus`]).
    "xyz.tonk/send-email-invitation", Never =>
    SendEmailInvitation {
        /// The invitation.
        id: String,
        /// Whom to mail it to.
        email: String,
        /// The space.
        space: Entity,
        /// The account it is sent for.
        account: Entity,
    }

    /// Take up a mailed invitation. Its outcome is kept on this command's own
    /// entity ([`EmailInvitationStatus`]).
    "xyz.tonk/claim-email-invitation", Never =>
    ClaimEmailInvitation {
        /// The invitation.
        id: String,
        /// The account that takes it up.
        account: Entity,
    }

    /// Manage or redeem a personal invitation. The answer is kept on this
    /// command's own entity ([`PersonalInviteResult`]).
    "xyz.tonk/personal-invite", Never =>
    PersonalInvite {
        /// The account.
        account: Entity,
        /// The request as JSON, which may hold a secret.
        request: String,
    }

    /// Stamp the tab's site for the path the tab is at.
    ///
    /// Sent by `<tonk-site>`, which makes its site's entity once (`site:<uuid>`)
    /// and sends this *as* that entity, again with a new path when the tab
    /// navigates. The handler matches the path against the routes of the branch
    /// it was sent on and stamps [`crate::site::Site`] there, in the session.
    "xyz.tonk/load", Never =>
    Load {
        /// The path the tab is at.
        path: String,
    }

    /// `site/select`: what the page in a tab has selected, reported by the
    /// page as it changes. The handler records it on the tab's site as
    /// `xyz.tonk.site/selection`, in the session overlay of the branch it came
    /// from and of the profile, so rules and the palette read it as a site
    /// fact. An empty `text` clears it.
    "xyz.tonk/site-select", Never =>
    SiteSelect {
        /// The tab's site.
        site: Entity,
        /// The selected text; empty when the selection was cleared.
        text: String,
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Take the page that asked back to the hub.
    ///
    /// What the FAB's home button does with a link, as a command, so it can be
    /// said: the handler posts a navigation to the originating page, the way a
    /// join lands its tab on the new space.
    "xyz.tonk/home", Never =>
    Home {
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// `library/install`: add one of the library's components (notebook,
    /// table, …) to the space it is said in. Additive: the component's
    /// definitions are evaluated into the branch beside what is there, and the
    /// space's installed seed is neither recorded nor replaced.
    "xyz.tonk.library/install", Runs =>
    InstallComponent {
        /// Which component: `tonk:library/<name>`.
        component: Entity,
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// `intent/interpret`: what was typed in the command palette, where it
    /// was opened. The handler is the parser: it records the expression (the
    /// input, the site, and the site's selection) and one `intent` per command
    /// the input could mean, in the session overlay of the branch it came from.
    /// Rules derive values for those commands' fields onto the intents, and
    /// [`Suggest`] reads them back as readings.
    "xyz.tonk/intent-interpret", Never =>
    Interpret {
        /// The palette's opening it belongs to.
        expression: Entity,
        /// Exactly what is typed.
        input: String,
        /// The tab's site.
        site: Entity,
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// What a line typed in the palette could mean. Answered by one
    /// `intent/reading` per reading and an `intent/answer`, in the `session:`
    /// layer of the branch it was sent on, all naming this command.
    "xyz.tonk/intent-suggest", Never =>
    Suggest {
        /// The caller's clock in milliseconds.
        now: f64,
        /// What was typed; empty asks for the menu. Left out where `expression`
        /// names what was typed.
        input: Option<String>,
        /// How many readings at most.
        max: Option<u64>,
        /// The entity the page shows: what "this" means.
        subject: Option<Entity>,
        /// The tab's site, whose selection is tried in every reading.
        site: Option<Entity>,
        /// An expression [`Interpret`] recorded.
        expression: Option<Entity>,
        /// What was run from the palette before, kept on another branch, as JSON.
        memory: Option<String>,
    }

    /// Start adding an account to this profile (the bar's "add an account").
    /// The page does it: the handler only records on the tab's site that it was
    /// asked.
    "xyz.tonk.account/add", Never =>
    AddAccount {
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Copy a link that invites someone into the space (the bar's share).
    /// The page does it: the handler only records on the tab's site that it was
    /// asked.
    "xyz.tonk.space/share-link", Never =>
    ShareLink {
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Show who is in the space (the bar's members panel).
    /// The page does it: the handler only records on the tab's site that it was
    /// asked.
    "xyz.tonk.space/view-members", Never =>
    ViewMembers {
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Invite an agent into the space (the bar's agent panel).
    /// The page does it: the handler only records on the tab's site that it was
    /// asked.
    "xyz.tonk.agent/connect", Never =>
    ConnectAgent {
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Connect this space, or confirm the email that would.
    /// The page does it: the handler only records on the tab's site that it was
    /// asked.
    "xyz.tonk.space/connect", Never =>
    ConnectSpace {
        /// When it was asked, so asking again is a new command.
        time: f64,
    }

    /// Open the introspection overlay, to pick a display to look inside.
    /// The page does it: the handler only records on the tab's site that it was
    /// asked.
    "xyz.tonk.devtools/inspect", Never =>
    Inspect {
        /// When it was asked, so asking again is a new command.
        time: f64,
    }
}

/// The durable fact a `:tonk/invite` handler asserts: the public
/// delegation chain it minted, **keyed by the membership DID** (`this`).
///
/// Storing this is safe: a delegation chain is a scoped capability, not
/// a secret. The secret (the private seed) lives only on the
/// overlay-only [`Credential`].
#[derive(Concept, Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Authorization {
    /// The SPACE subject the invite is for — cardinality-one per space,
    /// so a re-mint supersedes the prior grant in place. The membership
    /// DID the invite admits is the proof chain's audience, not this key.
    pub this: Entity,
    /// The base58 delegation chain (`?access=`).
    pub proof: crate::domain::authorization::Proof,
    /// The sync remote endpoint (`&remote=`). Never empty — `run_invite` is
    /// the only handler that asserts an `Authorization`, and it refuses to
    /// mint one at all for a repository with no shareable remote.
    pub remote: crate::domain::authorization::Remote,
}

/// The overlay-only fact a `:tonk/invite` handler asserts: the private
/// seed of the membership keypair and the finished invite URL built from
/// it, **keyed by the membership DID** (`this`). Asserted into the
/// reactor's session overlay — never written to the branch tree, never
/// replicated — so the secrets stay out of storage while remaining
/// queryable by the share view.
#[derive(Concept, Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Credential {
    /// The membership DID — the same entity its [`Authorization`] is
    /// keyed by, so `:tonk/invitation` joins them.
    pub this: Entity,
    /// The base58 ed25519 seed (`#` fragment).
    pub seed: crate::domain::credential::Seed,
    /// The complete invite URL, shortened when the shortcut service
    /// answered. Carries the seed in its fragment, hence overlay-only.
    pub link: crate::domain::credential::Link,
}

/// Where a space's invite has got to — the single row the share control
/// renders, keyed by the space's **subject** DID.
///
/// Three nouns are close here and must stay distinct:
/// [`Invite`] is the COMMAND (the intent to share), [`crate::Invitation`]
/// is the durable record of a MINTED invite (keyed on the delegation
/// CID, used for revocation), and this is the per-space STATE the
/// control renders.
///
/// The share control subscribes to this and nothing else. It reads
/// `status`: `granted` copies the `url`, `requested` keeps waiting, and
/// **anything else** shows failed. That default is what lets a new
/// terminal status ship without touching the control, and it is why the
/// control never enumerates the terminal set.
///
/// Overlay-only. The url carries the membership seed in its fragment, so
/// it must not reach storage, and the row is a per-session view of an
/// in-flight request rather than a durable record. The durable record of
/// a minted invite is [`crate::Invitation`], keyed on the delegation CID.
///
/// `url` is optional, so one row covers every state with no sentinel
/// value: a request in flight simply has no url yet.
#[derive(Concept, Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct InviteState {
    /// The space's subject DID.
    pub this: Entity,
    /// One of the `invite:*` markers; see [`InviteState::REQUESTED`].
    pub status: crate::domain::invite::Status,
    /// The finished invite URL, once there is one.
    pub url: Option<crate::domain::invite::Url>,
}

impl InviteState {
    /// Asked for, and in progress. The control keeps waiting.
    pub const REQUESTED: &str = "invite:requested";
    /// Minted; `url` is present.
    pub const GRANTED: &str = "invite:granted";
    /// The account's service was withdrawn. Terminal.
    pub const SUSPENDED: &str = "invite:suspended";
    /// The upstream is not a UCAN endpoint, so no invite URL can
    /// express it. Terminal.
    pub const UNSHAREABLE: &str = "invite:unshareable";

    /// A request in flight, with no url yet.
    pub fn requested(space: Entity) -> Self {
        Self::marker(space, Self::REQUESTED)
    }

    /// A granted invite carrying its url.
    pub fn granted(space: Entity, url: String) -> Self {
        Self {
            this: space,
            status: crate::domain::invite::Status(
                Self::GRANTED.parse().expect("invite:granted parses"),
            ),
            url: Some(crate::domain::invite::Url(url)),
        }
    }

    /// A terminal state naming why no invite is possible.
    pub fn denied(space: Entity, status: &str) -> Self {
        Self::marker(space, status)
    }

    fn marker(space: Entity, status: &str) -> Self {
        Self {
            this: space,
            status: crate::domain::invite::Status(
                status.parse().expect("an invite:* marker parses"),
            ),
            url: None,
        }
    }
}

/// The overlay-only fact a refused `:tonk/invite` asserts: why the mint did
/// not happen, keyed by the space's **subject** DID (`this`) — the same
/// entity [`Credential`] is keyed by, so one subject carries both the
/// success and the refusal.
///
/// All three fields are asserted together. A concept resolves only when
/// every declared field is present, so a partial assert would never resolve
/// (the same all-fields-required gotcha `JoinStatus`/`JoinFailure` are split
/// to avoid).
#[derive(Concept, Debug, Clone, PartialEq, PartialOrd)]
pub struct ShareBlocked {
    /// The space's subject DID.
    pub this: Entity,
    /// Refusal class: `not-synced` | `unshareable-remote` | `attach-failed`.
    pub blocked: crate::domain::share::Blocked,
    /// The sentence shown to the user.
    pub detail: crate::domain::share::Detail,
    /// The refused command's timestamp, echoed so the share control can tell
    /// this refusal from a replay of an older one.
    pub time: crate::domain::share::Time,
}

/// The overlay-only fact tracking an in-flight join, at the fixed
/// `tonk:join/status` entity (`this`). Just `status` — `tonk:pending`
/// while claiming, `tonk:failed` on error — so this resolves the moment a
/// join starts (a concept that also required `reason`/`kind` would only
/// resolve once those exist, i.e. never in the pending state; see the
/// invite `:tonk/invitation` join for the same all-fields-required
/// gotcha). On success the handler retracts this fact and asserts the
/// durable space record instead; the failure detail lives on the
/// separate [`JoinFailure`] concept at the same entity. Overlay-only, so
/// the Hub (durable replicas) never shows in-flight or failed joins.
#[derive(Concept, Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct JoinStatus {
    /// The fixed `tonk:join/status` entity.
    pub this: Entity,
    /// `tonk:pending` | `tonk:failed`.
    pub status: crate::domain::join::Status,
}

/// The failure detail for a join, at the same `tonk:join/status` entity —
/// asserted (overlay-only) alongside `status: tonk:failed`. A separate
/// concept from [`JoinStatus`] so the pending state (status only) still
/// resolves; the view reads this for the error message when `status` is
/// `tonk:failed`.
#[derive(Concept, Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct JoinFailure {
    /// The fixed `tonk:join/status` entity (same as [`JoinStatus`]).
    pub this: Entity,
    /// Human-readable failure message.
    pub reason: crate::domain::join::Reason,
    /// Failure class: `malformed` | `audience-mismatch` | `claim-failed`.
    pub kind: crate::domain::join::Kind,
}

/// Session-only agent handoff state, keyed by the repository subject.
#[derive(Concept, Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AgentHandoffState {
    /// Repository subject.
    pub this: Entity,
    /// Ready marker or pending/failure message.
    pub status: crate::domain::agent_handoff::Status,
    /// Scoped URL when ready; empty otherwise.
    pub link: crate::domain::agent_handoff::Link,
    /// Required account; device placeholder until a signed-in account resolves.
    pub account: crate::domain::agent_handoff::Account,
}

/// EmailInvitationStatus through the profile command channel.
#[derive(Concept, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EmailInvitationStatus {
    /// Request entity; outcomes reuse this entity.
    pub this: Entity,
    /// state for this operation.
    pub state: crate::domain::email_invitation_status::State,
    /// message for this operation.
    pub message: crate::domain::email_invitation_status::Message,
}

/// An answer in the profile overlay, never in replicated data.
#[derive(Concept, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PersonalInviteResult {
    /// Identifies the request.
    pub this: Entity,
    /// Safe status or account-private management response.
    pub result: crate::domain::personal_invite::Answer,
}

impl std::fmt::Debug for EmailInvitationStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EmailInvitationStatus { .. }")
    }
}

impl std::fmt::Debug for PersonalInviteResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PersonalInviteResult { .. }")
    }
}

#[cfg(test)]
mod share_blocked {
    #[cfg(target_arch = "wasm32")]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test_configure!(run_in_browser);

    #[dialog_common::test]
    fn it_derives_the_share_attribute_names() {
        assert_eq!(
            crate::domain::share::Blocked::the().to_string(),
            "xyz.tonk.share/blocked"
        );
        assert_eq!(
            crate::domain::share::Detail::the().to_string(),
            "xyz.tonk.share/detail"
        );
        assert_eq!(
            crate::domain::share::Time::the().to_string(),
            "xyz.tonk.share/time"
        );
    }
}

#[cfg(test)]
mod tests {
    #[cfg(target_arch = "wasm32")]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test_configure!(run_in_browser);

    use super::*;

    fn create() -> CreateSpace {
        CreateSpace {
            this: "cmd:1".parse().unwrap(),
            name: "Garden".into(),
            open: None,
            description: None,
            copy_from: Some("did:key:zOther".parse().unwrap()),
            template: None,
            seed: None,
            remote: None,
        }
    }

    #[dialog_common::test]
    fn it_reads_the_command_it_sent() {
        let mut changes = Changes::new();
        create().send(&mut changes);
        let relation: dialog_corpus::Relation = CreateSpace::RELATION.parse().unwrap();
        let sent = changes.cell(Some(&channel_layer()), &relation, create().this());
        let rows: Vec<Fact> = sent
            .iter()
            .map(|change| Fact {
                the: relation.clone(),
                of: create().this,
                is: change.asserted().expect("it is asserted").clone(),
            })
            .collect();
        assert_eq!(rows.len(), 1, "one record");
        assert_eq!(CreateSpace::landed(&rows), Ok(create()));
        let other = Join::landed(&rows);
        assert_eq!(other, Err("`:tonk/join` is sent as one record".into()));
    }

    #[dialog_common::test]
    fn it_sends_by_name_where_no_library_says_how() {
        let mut changes = Changes::new();
        create().send(&mut changes);
        let mut invocation = create().request().invoke;
        assert_eq!(sent(&invocation), Ok(changes));
        invocation.record.insert("nmae".into(), json!("Garden"));
        let refused = Err("`:space/create` has no member `:nmae`".into());
        assert_eq!(sent(&invocation), refused);
        invocation.record = Map::from_iter([("name".to_string(), json!(3))]);
        assert_eq!(
            sent(&invocation),
            Err("`:space/create` needs its `:name`, text".into())
        );
    }

    #[dialog_common::test]
    fn it_says_which_member_is_missing() {
        let record = Composite::map([]).unwrap();
        let read = CreateSpace::read("cmd:1".parse().unwrap(), &record);
        assert_eq!(read, Err("`:space/create` needs its `:name`, text".into()));
    }

    #[dialog_common::test]
    fn it_asks_by_the_name_the_library_declares() {
        let request = serde_json::to_value(create().request()).unwrap();
        let sent = json!({ "invoke": {
            "command": ":space/create",
            "record": { "name": "Garden", "copy-from": "did:key:zOther" },
            "this": "cmd:1",
        } });
        assert_eq!(request, sent);
    }

    #[dialog_common::test]
    fn it_has_each_command_once() {
        let mut relations: Vec<_> = commands().iter().map(|entry| entry.relation).collect();
        let all = relations.len();
        relations.sort();
        relations.dedup();
        assert_eq!(relations.len(), all);
    }
}
