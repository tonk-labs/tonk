//! Propose, then apply: a change the model asks for that the person
//! confirms in the chat first.
//!
//! - A model-visible tool proposes: the writer of the space for the MCP
//!   session dry-runs the change and holds it under a fresh id
//!   ([`Proposals`]). The tool's result is an ask card ([`super::card`])
//!   with what the dry run would change, and changes nothing.
//! - The card's answers call app-only tools: [`APPLY`] writes the held
//!   change, once; [`DISMISS`] drops it. Each answers the card that
//!   replaces the ask, and the card tells the model what happened.
//!
//! An id is good for one answer, on the writer that holds it. A writer
//! belongs to one space and one MCP session (its key is derived from the
//! session id, and the Host Worker names its object by that key), so an
//! id from another session, or for another space, is not found there. A
//! held change lives in the writer's memory: a writer that is evicted or
//! recycled forgets it, and the person is told to ask again.
//!
//! `tonk_evaluate` with `confirm: true` is the one proposer today. A
//! document that runs a [key command](names_key_command) is proposed whatever
//! the agent sends: the person confirms it, alone, before it runs.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use dialog_corpus::Value as Held;
use dialog_notation::{Syntax, parse};
use serde_json::{Value, json};
use tonk_schema::command::{
    Entry, ExpelMember, FromAgents, Invite, RenameRepository, Sent as _, commands,
};
use tonk_worker_api::{Match, Row, Sends};

use super::card::{Agent, Card, Disc, Look, Place, Role};

/// The app-only tool that applies a held change.
pub const APPLY: &str = "tonk_proposal_apply";

/// The app-only tool that drops a held change.
pub const DISMISS: &str = "tonk_proposal_dismiss";

/// The writer's route that dry-runs a document and holds it (`POST`, the
/// document as `text/plain`), answering [`held`].
pub const PROPOSE_ROUTE: &str = "/api/proposals";

/// The writer's route that applies a held change (`POST`, `{"id"}`),
/// answering the evaluation.
pub const APPLY_ROUTE: &str = "/api/proposals/apply";

/// The writer's route that drops a held change (`POST`, `{"id"}`).
pub const DISMISS_ROUTE: &str = "/api/proposals/dismiss";

/// Hold a passlink request on the selected space writer.
pub const SHARE_ROUTE: &str = "/api/proposals/share-link";
/// Model-visible request for a passlink.
pub const SHARE: &str = "tonk_create_share_link";

/// The agent space writer's route that holds leaving a space (`POST`,
/// `{"space"}`), answering the held proposal's id.
pub const LEAVE_ROUTE: &str = "/api/proposals/leave";

/// The model's tool that asks the person to let the agent leave a space.
pub const LEAVE: &str = "tonk_leave_space";

/// The model's tool that asks the person to rename a space: the space's
/// own `:tonk/rename-repository`, held as a key command.
pub const RENAME: &str = "tonk_rename_space";

/// The model's tool that asks the person to remove a member from a space:
/// the space's own `:member/expel`, held as a key command.
pub const REMOVE_MEMBER: &str = "tonk_remove_member";

/// The longest name [`RENAME`] takes, as `tonk_create_space` caps it.
pub const NAME_LIMIT: usize = 100;

/// The document that renames `space` to `name`. The name is written by the
/// notation's own printer, so none can add a member or a form beside it.
pub fn rename_document(space: &str, name: &str) -> String {
    let name = Syntax::Constant(Held::String(name.into()));
    let command = RenameRepository::name();
    format!("({command}! {{:space {space} :name {name}}})")
}

/// The document that removes `member`.
pub fn remove_member_document(member: &str) -> String {
    format!("({}! {{:member {member}}})", ExpelMember::name())
}

/// How long a change is held, in seconds.
pub const LIFETIME: u64 = 30 * 60;

/// The most changes one writer holds; a new one drops the oldest.
pub(super) const MOST: usize = 16;

/// The changes an ask lists before it says how many more there are.
const LISTED: usize = 5;

/// Changes a writer holds until the person answers.
#[derive(Default)]
pub struct Proposals {
    held: parking_lot::Mutex<Vec<Holding>>,
}

struct Holding {
    id: String,
    document: String,
    /// The revision the document was previewed at, as the worker
    /// answered it (`null` for an empty branch).
    revision: Value,
    /// What the preview showed the person: its matches before and after.
    seen: Value,
    effect: Effect,
    expires: u64,
}

/// What a held proposal does once the person applies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Write the document onto the revision it was previewed at.
    Document,
    /// Write a [key command](names_key_command), alone in its document, as a
    /// plain write: a revision-checked one refuses commands, and the
    /// person confirmed the command and the inputs the document spells
    /// out, so nothing else can come along with it.
    Command,
    /// Mint an ordinary share link after the person approves.
    Passlink,
    /// Leave the space the document names: drop every grant the agent
    /// space holds for it.
    Leave,
}

/// A held change, taken to be answered.
#[derive(Debug, PartialEq)]
pub struct Taken {
    /// The document.
    pub document: String,
    /// The revision it was previewed at.
    pub revision: Value,
    /// What its preview showed: [`seen`] of the preview's evaluation.
    pub seen: Value,
    /// What applying it does.
    pub effect: Effect,
}

/// What a preview `evaluation` shows the person: its matches before and
/// after, which an answer compares with a fresh preview.
pub fn seen(evaluation: &Value) -> Value {
    json!({
        "before": evaluation["matches_before"],
        "after": evaluation["matches_after"],
    })
}

/// Why a held change cannot be answered.
#[derive(Debug, PartialEq, Eq)]
pub struct Gone;

impl Proposals {
    /// Hold `document`, previewed at `revision` and showing `seen`, until
    /// `now + LIFETIME`, to be applied as `effect` says. Answers its id and
    /// when it lapses.
    pub fn hold(
        &self,
        document: String,
        revision: Value,
        seen: Value,
        effect: Effect,
        now: u64,
    ) -> (String, u64) {
        let id = B64.encode(rand::random::<[u8; 16]>());
        let expires = now + LIFETIME;
        let mut held = self.held.lock();
        held.retain(|held| held.expires > now);
        if held.len() >= MOST {
            held.remove(0);
        }
        held.push(Holding {
            id: id.clone(),
            document,
            revision,
            seen,
            effect,
            expires,
        });
        (id, expires)
    }

    /// The change held as `id` and the revision it was previewed at, no
    /// longer held: each is answered once.
    ///
    /// # Errors
    ///
    /// [`Gone`] when no change is held as `id`: it was answered, it lapsed,
    /// or another writer holds it.
    pub fn take(&self, id: &str, now: u64) -> Result<Taken, Gone> {
        let mut held = self.held.lock();
        held.retain(|held| held.expires > now);
        let at = held.iter().position(|held| held.id == id).ok_or(Gone)?;
        let held = held.remove(at);
        Ok(Taken {
            document: held.document,
            revision: held.revision,
            seen: held.seen,
            effect: held.effect,
        })
    }
}

/// The key commands: those that change who may use a space or what it is
/// called. A document that runs one is asked first, whatever the agent sends,
/// and is held only when the command is all it does.
pub fn key_commands() -> impl Iterator<Item = Entry> {
    let commands = commands().into_iter();
    commands.filter(|command| command.agents == FromAgents::Asks)
}

/// Whether `document` calls a key command by its own name
/// (`(:tonk/invite! …)`), so it is proposed at once. A shortcut only: the
/// writer refuses a key command a plain write runs, however the document
/// spells it, and the endpoint then proposes the document instead.
pub fn names_key_command(document: &str) -> bool {
    key_commands().any(|command| document.contains(&format!("({}!", command.name())))
}

/// A [key command](key_commands) an evaluation runs, with what it is sent.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyCommand {
    /// Its name, `:member/expel`, whatever the space calls it.
    pub name: String,
    /// The relation it is sent on, and its members.
    sends: Sends,
}

/// The first [key command](key_commands) `evaluation` runs, if any. It is
/// told by what is sent, not by how the document or the space spells it.
pub fn key_command(evaluation: &Value) -> Option<KeyCommand> {
    let mut sent = sends(evaluation).into_iter();
    sent.find_map(|sends| {
        let command = key_commands().find(|command| command.relation == sends.relation)?;
        Some(KeyCommand {
            name: command.name(),
            sends,
        })
    })
}

/// What `evaluation` sends.
pub fn sends(evaluation: &Value) -> Vec<Sends> {
    let rows = blocks(evaluation, "matches_after").into_iter();
    let rows = rows.flat_map(|block| block.results);
    rows.flat_map(|row| row.sends).collect()
}

/// Whether the one thing `evaluation` does is to send one command, written
/// out: no other form beside it, which could bind its members to other values
/// by the time the person answers or write something along with it, no other
/// fact in the form, and no syntax of the space's own, which another writer
/// may change meanwhile.
pub fn sends_alone(evaluation: &Value) -> bool {
    let blocks = blocks(evaluation, "matches_after");
    let [block] = &blocks[..] else {
        return false;
    };
    let [row] = &block.results[..] else {
        return false;
    };
    let one = match parse(&row.text).as_deref() {
        Ok([Syntax::Application(head, said)]) => {
            head.as_label().is_some()
                || matches!(**head, Syntax::Constant(_)) && said.items.len() == 2
        }
        _ => false,
    };
    one && row.sends.len() == 1
}

/// The blocks `evaluation` (a worker's `/evaluate` answer) holds under `key`.
fn blocks(evaluation: &Value, key: &str) -> Vec<Match> {
    serde_json::from_value(evaluation[key].clone()).unwrap_or_default()
}

/// What a key command does, in a person's words.
struct Said {
    ask: String,
    act: &'static str,
    decline: &'static str,
    done: String,
}

impl KeyCommand {
    fn member(&self, name: &str) -> Option<&str> {
        let member = self.sends.record.get(name)?;
        member.as_str().filter(|value| !value.is_empty())
    }

    /// The space it names, where it names one.
    pub fn space(&self) -> Option<&str> {
        self.member("space")
    }

    /// Whether it makes an invite.
    pub fn invites(&self) -> bool {
        self.sends.relation == Invite::RELATION
    }

    /// Its words, about `space` (the space's name, as a card says it).
    fn said(&self, space: &str) -> Said {
        match &*self.sends.relation {
            RenameRepository::RELATION => {
                let name = self.member("name").unwrap_or("a new name");
                Said {
                    ask: format!("rename {space} to {name}"),
                    act: "rename it",
                    decline: "keep the name",
                    done: format!("renamed {space} to {name}"),
                }
            }
            ExpelMember::RELATION => {
                let member = self.member("member").map_or("a member".to_owned(), short);
                Said {
                    ask: format!("remove {member} from {space}"),
                    act: "remove them",
                    decline: "keep them",
                    done: format!("removed {member} from {space}"),
                }
            }
            _ if self.invites() => Said {
                ask: format!("make an invite to {space}"),
                act: "make the invite",
                decline: "not now",
                done: format!("made an invite to {space}"),
            },
            _ => {
                let command = words(&self.name);
                Said {
                    ask: format!("run {command} in {space}"),
                    act: "run it",
                    decline: "not now",
                    done: format!("ran {command} in {space}"),
                }
            }
        }
    }

    /// What the person is told it gives or takes away, beside its ask.
    fn ledger(&self, space: &str) -> (&'static str, String) {
        match &*self.sends.relation {
            ExpelMember::RELATION => ("they lose", format!("their access to {space}")),
            _ if self.invites() => ("it gives", format!("a link that lets someone join {space}")),
            _ => ("who sees it", format!("everyone in {space}")),
        }
    }
}

/// The name of a relation or a command in words: "library install".
fn words(name: &str) -> String {
    let name = name.trim_start_matches(':');
    name.replace(['/', '-', '_', '.'], " ")
}

/// A DID or URI short enough for a card: its last part, cut at 12.
fn short(uri: &str) -> String {
    let tail = uri
        .rsplit([':', '/', '#'])
        .find(|part| !part.is_empty())
        .unwrap_or(uri);
    if tail.chars().count() > 16 {
        format!("{}…", tail.chars().take(12).collect::<String>())
    } else {
        tail.to_owned()
    }
}

/// What [`PROPOSE_ROUTE`] answers: the held change's id and expiry, and
/// the dry run's evaluation.
pub fn held(id: &str, expires: u64, evaluation: Value) -> Value {
    json!({ "proposal": { "id": id, "expires": expires }, "evaluation": evaluation })
}

/// Tools appended to `tools/list`.
pub fn tools() -> Vec<Value> {
    let arguments = json!({
        "type": "object",
        "properties": {
            "space": {
                "type": "string",
                "pattern": "^did:key:[A-Za-z0-9]+$",
            },
            "id": { "type": "string", "minLength": 1, "maxLength": 64 },
            // The space a held leave is for, so its answer can name it.
            "share": {"type":"boolean","description":"Answer a passlink card."},
            "leave": {
                "type": "string",
                "pattern": "^did:key:[A-Za-z0-9]+$",
            },
        },
        "required": ["space", "id"],
        "additionalProperties": false,
    });
    let app_only = json!({
        "ui": { "visibility": ["app"] },
        "openai/visibility": "private",
    });
    vec![
        json!({
            "name": SHARE, "title": "Ask to create a Tonk share link",
            "description": "Ask the person to make a passlink for a space with sharing enabled. Anyone with the approved link can join and write. The card provides the link after approval.",
            "inputSchema":{"type":"object","properties":{"space":{"type":"string","pattern":"^did:key:[A-Za-z0-9]+$"}},"required":["space"],"additionalProperties":false},
            "annotations":{"readOnlyHint":true,"destructiveHint":false,"openWorldHint":false},
            "_meta":super::card::tool_meta()
        }),
        json!({
            "name": LEAVE,
            "title": "Ask to leave a Tonk space",
            "description": "Ask the person to let you leave one of the spaces granted to you. \
                Shows a card in the chat; nothing changes until they confirm there, and the \
                card tells you when they do. Leaving drops your access to the space; what you \
                added stays in it. Your own space cannot be left.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "space": {
                        "type": "string",
                        "pattern": "^did:key:[A-Za-z0-9]+$",
                        "description": "The space's exact subject, from tonk_list_spaces.",
                    },
                },
                "required": ["space"],
                "additionalProperties": false,
            },
            // It holds the request and shows the card; it changes nothing.
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "openWorldHint": false },
            "_meta": {
                "ui": { "resourceUri": super::card::CARD_URI },
                "openai/outputTemplate": super::card::CARD_URI,
                "openai/widgetAccessible": true,
            },
        }),
        json!({
            "name": RENAME,
            "title": "Ask to rename a Tonk space",
            "description": "Ask the person to rename a space. Shows a card in the chat; \
                nothing changes until they confirm there, and the card tells you when they \
                do. The new name replaces the old one for everyone in the space. Needs write \
                access to the space (see tonk_list_spaces).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "space": {
                        "type": "string",
                        "pattern": "^did:key:[A-Za-z0-9]+$",
                        "description": "The space's exact subject, from tonk_list_spaces.",
                    },
                    "name": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": NAME_LIMIT,
                        "description": "The space's new name.",
                    },
                },
                "required": ["space", "name"],
                "additionalProperties": false,
            },
            // It holds the rename and shows the card; it changes nothing.
            // The card's tonk_proposal_apply does the rename.
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "openWorldHint": false },
            "_meta": {
                "ui": { "resourceUri": super::card::CARD_URI },
                "openai/outputTemplate": super::card::CARD_URI,
                "openai/widgetAccessible": true,
            },
        }),
        json!({
            "name": REMOVE_MEMBER,
            "title": "Ask to remove a member from a Tonk space",
            "description": "Ask the person to remove a member from a space. Shows a card in \
                the chat; nothing changes until they confirm there, and the card tells you \
                when they do. The member loses their access to the space; what they added \
                stays in it. Find the member's DID as the `member` field of the space's \
                `member` concept (tonk_query). Needs write access to the space (see \
                tonk_list_spaces).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "space": {
                        "type": "string",
                        "pattern": "^did:key:[A-Za-z0-9]+$",
                        "description": "The space's exact subject, from tonk_list_spaces.",
                    },
                    "member": {
                        "type": "string",
                        "pattern": "^did:key:[A-Za-z0-9]+$",
                        "description": "The member account's DID: the `member` field of their roster row.",
                    },
                },
                "required": ["space", "member"],
                "additionalProperties": false,
            },
            // It holds the removal and shows the card; it changes nothing.
            // The card's tonk_proposal_apply revokes the access.
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "openWorldHint": false },
            "_meta": {
                "ui": { "resourceUri": super::card::CARD_URI },
                "openai/outputTemplate": super::card::CARD_URI,
                "openai/widgetAccessible": true,
            },
        }),
        json!({
            "name": APPLY,
            "title": "Apply a confirmed change",
            "description": "Apply a change the person confirmed. Called by the card.",
            "inputSchema": arguments,
            // It writes the held change, which may change or remove data,
            // as tonk_evaluate does.
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": false,
                "openWorldHint": false,
            },
            "_meta": app_only,
        }),
        json!({
            "name": DISMISS,
            "title": "Drop a declined change",
            "description": "Drop a change the person declined. Called by the card.",
            "inputSchema": arguments,
            // It forgets the held change and writes nothing to the space.
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "openWorldHint": false,
            },
            "_meta": app_only,
        }),
    ]
}

/// What a card says about a space: where, the role there, and who acts.
#[derive(Debug, Clone)]
pub struct Context {
    /// The space.
    pub place: Place,
    /// The role there; `None` where the connection cannot read it.
    pub role: Option<Role>,
    /// The agent acting.
    pub agent: Agent,
    /// Whether the space is the agent's own.
    pub home: bool,
    /// The provider's origin, where Tonk opens in the person's browser.
    pub origin: String,
}

impl Context {
    /// The space in Tonk.
    fn in_tonk(&self) -> String {
        format!(
            "{}/space/{}",
            self.origin.trim_end_matches('/'),
            self.place.did
        )
    }

    /// Where the person manages their agents' access in Tonk.
    fn agents_in_tonk(&self) -> String {
        format!("{}/settings", self.origin.trim_end_matches('/'))
    }
}

/// One line of what a dry run or a write changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    /// `+` added, `−` removed, `~` changed.
    pub mark: &'static str,
    /// Its name for a person.
    pub name: String,
    /// What kind of thing it is: an `item` for an entity's facts, a
    /// `command`, or what a definition makes (`view`, `concept`, `rule`).
    pub kind: Option<String>,
    /// The entity, or what is defined or sent, as notation has it.
    pub this: String,
    /// Whether it is a command the document runs, not a durable fact.
    pub command: bool,
}

/// What an evaluation says of one entity: each relation or, of a record,
/// each member, with its value.
#[derive(Default)]
struct Facts {
    this: String,
    before: Vec<(String, Syntax)>,
    after: Vec<(String, Syntax)>,
}

/// What `evaluation` (a worker's `/evaluate` answer) changes: a line for each
/// entity some fact of which it writes or takes, for each definition it makes
/// or takes back and for each command it sends. What reads the same before
/// and after changed nothing, so a form that only asks lists none.
pub fn changed(evaluation: &Value) -> Vec<Changed> {
    enum Line {
        Facts(usize),
        Other(Changed),
    }
    let before = blocks(evaluation, "matches_before");
    let after = blocks(evaluation, "matches_after");
    let mut entities: Vec<Facts> = Vec::new();
    let mut lines = Vec::new();
    for (at, block) in after.into_iter().enumerate() {
        let was = before.get(at).map_or(&[][..], |block| &block.results);
        let stood = was.iter().map(|row| (row, true));
        for (row, stood) in stood.chain(block.results.iter().map(|row| (row, false))) {
            let Some((this, facts)) = facts(row) else {
                let kept = match stood {
                    true => block.results.contains(row),
                    false => was.contains(row),
                };
                if !kept {
                    lines.push(Line::Other(made(row, &block.label, stood)));
                }
                continue;
            };
            let known = entities.iter().position(|entity| entity.this == this);
            let entity = known.unwrap_or_else(|| {
                lines.push(Line::Facts(entities.len()));
                entities.push(Facts {
                    this,
                    ..Facts::default()
                });
                entities.len() - 1
            });
            let entity = &mut entities[entity];
            let side = match stood {
                true => &mut entity.before,
                false => &mut entity.after,
            };
            for fact in facts {
                if !side.contains(&fact) {
                    side.push(fact);
                }
            }
        }
    }
    let lines = lines.into_iter().filter_map(|line| match line {
        Line::Facts(at) => entities[at].changed(),
        Line::Other(changed) => Some(changed),
    });
    lines.collect()
}

impl Facts {
    /// The line for it, where anything of it changes.
    fn changed(&self) -> Option<Changed> {
        let added = self.after.iter().any(|fact| !self.before.contains(fact));
        let taken = self.before.iter().any(|fact| !self.after.contains(fact));
        let mark = match (added, taken) {
            (false, false) => return None,
            _ if self.before.is_empty() => "+",
            _ if self.after.is_empty() => "−",
            _ => "~",
        };
        Some(Changed {
            mark,
            name: self.name(),
            kind: Some("item".to_owned()),
            this: self.this.clone(),
            command: false,
        })
    }

    /// Its name for a person: its name, title or label, else the one thing
    /// said of it, else the last part of its URI.
    fn name(&self) -> String {
        let facts = match self.after.is_empty() {
            true => &self.before,
            false => &self.after,
        };
        if let Some(name) = named(facts) {
            return name;
        }
        let tail = short(&self.this);
        match &facts[..] {
            [(said, _)] => format!("{} of {tail}", last(said)),
            _ => tail,
        }
    }
}

/// The text a person knows a thing by, among what is said of it.
fn named(facts: &[(String, Syntax)]) -> Option<String> {
    let texts = |name: &'static str| {
        let named = facts.iter().filter(move |(said, _)| last(said) == name);
        named.filter_map(|(_, value)| match value {
            Syntax::Constant(Held::String(text)) => Some(text.trim()),
            _ => None,
        })
    };
    let names = ["name", "title", "label", "text"].into_iter();
    let mut names = names.flat_map(texts).filter(|text| !text.is_empty());
    names.next().map(ToOwned::to_owned)
}

/// The last part of the name of a relation or a member: `title`.
fn last(name: &str) -> &str {
    let name = name.trim_end_matches('*');
    name.rsplit(['/', '.', ':', ' ']).next().unwrap_or(name)
}

/// The entity `row` is a fact of and what it says of it; `None` where it is
/// a definition or a command.
fn facts(row: &Row) -> Option<(String, Vec<(String, Syntax)>)> {
    let mut forms = parse(&row.text).ok()?;
    let Syntax::Application(this, said) = forms.pop()? else {
        return None;
    };
    let fact = !row.transient && this.as_label().is_none();
    if !fact || !matches!(*this, Syntax::Constant(_)) {
        return None;
    }
    let mut facts = Vec::new();
    for pair in said.items.as_chunks::<2>().0 {
        let relation = pair[0].to_string();
        match &pair[1] {
            // Where it is kept.
            _ if relation == ":in" => {}
            Syntax::Map(members) => facts.extend(
                members
                    .iter()
                    .map(|(name, value)| (format!("{relation} {name}"), value.clone())),
            ),
            value => facts.push((relation, value.clone())),
        }
    }
    Some((this.to_string(), facts))
}

/// The line for `row` of the block `label`, which is no fact: a command, or a
/// definition, made or, where it only `stood`, taken back.
fn made(row: &Row, label: &str, stood: bool) -> Changed {
    let command = row.transient;
    let forms = parse(&row.text).unwrap_or_default();
    let word = match forms.first() {
        Some(Syntax::Application(head, _)) => match &**head {
            Syntax::Reference(word) => Some(word.as_str()),
            _ => None,
        },
        _ => None,
    };
    let view = |name: &str| {
        let domain = name.split('/').next().unwrap_or(name);
        domain == "view" || domain.ends_with(".view") || domain.ends_with("-view")
    };
    let kind = match word {
        _ if command => "command",
        Some(word) if view(word) || view(label) => "view",
        Some("deduce" | "induce" | "rule") => "rule",
        Some(word) => last(word),
        None => "definition",
    };
    // A command is named by what is sent, not by the space's word for it.
    let sent = row.sends.first();
    let sent = sent.and_then(|sends| {
        commands()
            .into_iter()
            .find(|c| c.relation == sends.relation)
    });
    let label = sent.map_or(label.to_owned(), |command| {
        command.name().trim_start_matches(':').to_owned()
    });
    Changed {
        mark: if stood { "−" } else { "+" },
        name: match label.is_empty() {
            true => kind.to_owned(),
            false => label.clone(),
        },
        kind: Some(kind.to_owned()),
        this: match label.is_empty() {
            true => row.text.clone(),
            false => label,
        },
        command,
    }
}

/// What a change does, as one verb and its object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    verb: Verb,
    /// The one thing it changes by name, or how many: "Sun hat", "3 items".
    object: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verb {
    Add,
    Remove,
    Change,
    Run,
}

impl Summary {
    /// What `changes` do: durable changes first (all added, all removed,
    /// or otherwise changed), else the command they run. `None` when they
    /// do nothing.
    pub fn of(changes: &[Changed]) -> Option<Self> {
        let durable: Vec<&Changed> = changes.iter().filter(|change| !change.command).collect();
        if durable.is_empty() {
            let command = changes.iter().find(|change| change.command)?;
            return Some(Self {
                verb: Verb::Run,
                object: words(&command.name),
            });
        }
        let verb = if durable.iter().all(|change| change.mark == "+") {
            Verb::Add
        } else if durable.iter().all(|change| change.mark == "−") {
            Verb::Remove
        } else {
            Verb::Change
        };
        let object = match durable.as_slice() {
            [one] => one.name.clone(),
            many => format!("{} items", many.len()),
        };
        Some(Self { verb, object })
    }

    /// The request, as an ask says it: "add 3 items to Family trip".
    pub fn ask(&self, space: &str) -> String {
        let object = &self.object;
        match self.verb {
            Verb::Add => format!("add {object} to {space}"),
            Verb::Remove => format!("remove {object} from {space}"),
            Verb::Change => format!("change {object} in {space}"),
            Verb::Run => format!("run {object} in {space}"),
        }
    }

    /// The main answer's words: "add 3 items".
    pub fn act(&self) -> String {
        let object = &self.object;
        match self.verb {
            Verb::Add => format!("add {object}"),
            Verb::Remove => format!("remove {object}"),
            Verb::Change => format!("change {object}"),
            Verb::Run => format!("run {object}"),
        }
    }

    /// The safe answer's words.
    fn decline(&self) -> &'static str {
        match self.verb {
            Verb::Add | Verb::Run => "not now",
            Verb::Change | Verb::Remove => "keep as is",
        }
    }

    /// The receipt, as a strip says it: "added 3 items to Family trip".
    pub fn done(&self, space: &str) -> String {
        let object = &self.object;
        match self.verb {
            Verb::Add => format!("added {object} to {space}"),
            Verb::Remove => format!("removed {object} from {space}"),
            Verb::Change => format!("changed {object} in {space}"),
            Verb::Run => format!("ran {object} in {space}"),
        }
    }
}

/// The ask for a change held as `id`, from its preview `evaluation`.
pub fn ask(context: &Context, id: &str, evaluation: &Value) -> Card {
    let space = context.place.label().to_owned();
    if let Some(key) = key_command(evaluation) {
        let said = key.said(&space);
        let (term, value) = key.ledger(&space);
        let arguments = json!({ "space": context.place.did, "id": id });
        return Card::ask(
            context.place.clone(),
            context.role,
            said.ask,
            context.agent.clone(),
        )
        .entry(term, value)
        .answer(said.decline, Look::Ring, DISMISS, arguments.clone())
        .answer(said.act, Look::Main, APPLY, arguments);
    }
    let changes = changed(evaluation);
    let summary = Summary::of(&changes);
    let (say, act, decline) = match &summary {
        Some(summary) => (summary.ask(&space), summary.act(), summary.decline()),
        // A write the preview lists nothing for, such as a rule.
        None => (
            format!("change {space}"),
            "change it".to_owned(),
            "keep as is",
        ),
    };
    let arguments = json!({ "space": context.place.did, "id": id });
    let mut card = Card::ask(
        context.place.clone(),
        context.role,
        say,
        context.agent.clone(),
    );
    for change in changes.iter().take(LISTED) {
        card = card.change(change.mark, change.name.clone(), change.kind.clone());
    }
    if changes.len() > LISTED {
        card = card.change("…", format!("{} more", changes.len() - LISTED), None);
    }
    card = card.entry("in", space.clone());
    card = if context.home {
        card.entry("who sees it", "you and this agent")
    } else {
        card.entry("who sees it", format!("everyone in {space}"))
    };
    card.answer(decline, Look::Ring, DISMISS, arguments.clone())
        .answer(act, Look::Main, APPLY, arguments)
}

/// The ask to leave the space `context` names, held as `id` by the agent
/// space `agent`'s writer.
pub fn leave_ask(context: &Context, id: &str, agent: &str) -> Card {
    let space = context.place.label();
    let arguments = json!({ "space": agent, "id": id, "leave": context.place.did });
    Card::ask(
        context.place.clone(),
        context.role,
        format!("leave {space}"),
        context.agent.clone(),
    )
    .entry("this agent", format!("loses access to {space}"))
    .entry("what it added", "stays in the space")
    .answer("stay", Look::Ring, DISMISS, arguments.clone())
    .answer("leave", Look::Main, APPLY, arguments)
}

/// The receipt for leaving the space `context` names: no disc and no
/// role, since the agent is no longer in it.
pub fn left(context: &Context) -> Card {
    Card::strip(
        Some(context.place.clone()),
        None,
        format!("left {}", context.place.label()),
        context.agent.clone(),
    )
    .by_agent()
}

/// The receipt for staying in the space `context` names.
pub fn stayed(context: &Context) -> Card {
    Card::strip(
        Some(context.place.clone()),
        context.role,
        format!(
            "nothing changed, and this agent stays in {}",
            context.place.label()
        ),
        context.agent.clone(),
    )
}

/// The receipt for a write whose answer is `evaluation`; `moved` says
/// whether it moved the branch's head.
pub fn receipt(context: &Context, evaluation: &Value, moved: bool) -> Card {
    let space = context.place.label();
    let strip = |say: String| {
        Card::strip(
            Some(context.place.clone()),
            context.role,
            say,
            context.agent.clone(),
        )
    };
    if let Some(key) = key_command(evaluation) {
        return strip(key.said(space).done).by_agent();
    }
    match Summary::of(&changed(evaluation)) {
        Some(summary) => strip(summary.done(space)).by_agent(),
        // A write the matches do not show, such as a rule or a schema.
        None if moved => strip(format!("changed {space}")).by_agent(),
        None => strip(format!("nothing changed in {space}")),
    }
}

/// The strip for a change that would change nothing, so is not asked.
pub fn nothing(context: &Context) -> Card {
    Card::strip(
        Some(context.place.clone()),
        context.role,
        format!("nothing changed in {}", context.place.label()),
        context.agent.clone(),
    )
}

/// The receipt for a change the person declined.
pub fn dismissed(context: &Context) -> Card {
    Card::strip(
        Some(context.place.clone()),
        context.role,
        format!("nothing changed in {}", context.place.label()),
        context.agent.clone(),
    )
}

/// A tell that a change is not saved because the space could not be
/// reached: the hollow disc, and try again or drop it.
pub fn not_saved(context: &Context) -> Card {
    let space = context.place.label();
    Card::tell(
        Some(context.place.clone()),
        context.role,
        "not saved",
        format!("This change isn’t saved because Tonk can’t reach {space}. Nothing in it changed."),
        context.agent.clone(),
    )
    .disc(Disc::Hollow)
    .answer_saying(
        "drop it",
        Look::Link,
        format!("dropped the change, and nothing changed in {space}"),
        "The person dropped the change that was not saved. Do not try it again unless they ask.",
    )
    .answer_saying(
        "try again",
        Look::Main,
        "asked to try again",
        "The person asked you to try the same change again. It was not saved: query the space \
         first, then write it once.",
    )
}

/// A tell that the space refused a change as written: it was reached,
/// so the disc stays filled, and nothing changed.
pub fn rejected(context: &Context, proposing: bool) -> Card {
    let space = context.place.label();
    let say = if proposing {
        format!(
            "I couldn’t prepare this change for {space}: it doesn’t fit the space as I wrote it."
        )
    } else {
        format!("I didn’t change {space}: the change doesn’t fit the space as I wrote it.")
    };
    Card::tell(
        Some(context.place.clone()),
        context.role,
        "not changed",
        say,
        context.agent.clone(),
    )
}

/// A tell that the space moved after the preview the person answered.
/// `again` is the same change held afresh at the space's new head, with
/// its preview, when it could be: its matches before are what the space
/// holds now (theirs), its matches after what the change would leave
/// (yours). Keep theirs drops it, use mine applies it. Who made the other
/// change is not known, so the sentence says "Someone".
pub fn moved(context: &Context, again: Option<(&str, &Value)>) -> Card {
    let changes = again
        .map(|(_, evaluation)| changed(evaluation))
        .unwrap_or_default();
    let one = match changes.as_slice() {
        [one] => Some(one),
        _ => None,
    };
    let mut place = context.place.clone();
    place.item = one.map(|one| one.name.clone());
    let label = format!(
        "{} changed",
        one.map_or(context.place.label(), |one| one.name.as_str())
    );
    let Some((id, evaluation)) = again else {
        return Card::tell(
            Some(place),
            context.role,
            label,
            "Someone changed this after I read it, so nothing is overwritten. Ask me to show it again.",
            context.agent.clone(),
        );
    };
    let arguments = json!({ "space": context.place.did, "id": id });
    let mut card = Card::tell(
        Some(place),
        context.role,
        label,
        "Someone changed this after I read it. Nothing is overwritten yet.",
        context.agent.clone(),
    );
    match one {
        Some(one) => {
            let theirs = said_of(evaluation, "matches_before", &one.this);
            let yours = said_of(evaluation, "matches_after", &one.this);
            let (theirs, yours) = differing(&theirs, &yours);
            card = card.entry("theirs", theirs.unwrap_or_else(|| "not there".to_owned()));
            card = card.entry("yours", yours.unwrap_or_else(|| "removed".to_owned()));
        }
        None => {
            if let Some(summary) = Summary::of(&changes) {
                card = card.entry("yours", summary.act());
            }
        }
    }
    card.answer("use mine", Look::Ring, APPLY, arguments.clone())
        .answer("keep theirs", Look::Main, DISMISS, arguments)
}

/// What the rows `evaluation` holds under `key` say of the entity `this`.
fn said_of(evaluation: &Value, key: &str, this: &str) -> Vec<(String, Syntax)> {
    let blocks = blocks(evaluation, key).into_iter();
    let rows = blocks.flat_map(|block| block.results);
    let said = rows.filter_map(|row| facts(&row));
    let mut all = Vec::new();
    for fact in said
        .filter(|(of, _)| of == this)
        .flat_map(|(_, facts)| facts)
    {
        if !all.contains(&fact) {
            all.push(fact);
        }
    }
    all
}

/// What differs between `theirs` and `yours`, each side's values in words:
/// "4 nights, needs parking". All of a side's where the other has none, and
/// `None` for a side that has none.
fn differing(
    theirs: &[(String, Syntax)],
    yours: &[(String, Syntax)],
) -> (Option<String>, Option<String>) {
    let words = |(_, value): &(String, Syntax)| match value {
        Syntax::Constant(Held::String(text)) => text.clone(),
        other => other.to_string(),
    };
    let side = |this: &[(String, Syntax)], other: &[(String, Syntax)]| {
        let shown = this.iter().filter(|fact| !other.contains(fact));
        let shown: Vec<String> = shown.map(words).collect();
        let shown = match shown.is_empty() {
            true => this.iter().map(words).collect(),
            false => shown,
        };
        (!this.is_empty()).then(|| shown.join(", "))
    };
    (side(theirs, yours), side(yours, theirs))
}

/// A tell that a held change can no longer be answered.
pub fn gone(context: &Context) -> Card {
    Card::tell(
        Some(context.place.clone()),
        context.role,
        "not applied",
        "This request expired or was already answered. Ask your agent for a new request.",
        context.agent.clone(),
    )
}

/// A tell that this connection may not reach the space: neither disc nor
/// role, since the agent is not in it. `lapsed` when its access ran out.
/// The alternative is to grant it in Tonk.
pub fn no_access(context: &Context, lapsed: bool) -> Card {
    let space = context.place.label();
    let (label, say, act) = if lapsed {
        (
            format!("access ended in {space}"),
            format!(
                "My access to {space} has ended. You can grant it again from your agents in Tonk."
            ),
            "grant it again ↗",
        )
    } else {
        (
            format!("no access to {space}"),
            format!(
                "I can’t open {space}: this agent has no access to it. You can grant it from your agents in Tonk."
            ),
            "grant it in tonk ↗",
        )
    };
    Card::tell(
        Some(context.place.clone()),
        None,
        label,
        say,
        context.agent.clone(),
    )
    .answer_opening(act, Look::Ring, context.agents_in_tonk())
}

/// A tell that the connection may only read the space it was asked to
/// change. The alternatives: make the change in Tonk, or skip it.
pub fn read_only(context: &Context) -> Card {
    let space = context.place.label();
    Card::tell(
        Some(context.place.clone()),
        context.role,
        format!("read only in {space}"),
        format!("I can only read {space}, so I didn’t change it. You can make the change in Tonk, or let me write from your agents."),
        context.agent.clone(),
    )
    .entry("this agent", "can read and search only")
    .entry("to let it write", "your agents in Tonk")
    .answer_saying(
        "skip",
        Look::Ring,
        format!("nothing changed in {space}"),
        "The person skipped the change: this connection may only read the space. Do not try \
         to write it again unless they grant write access.",
    )
    .answer_opening("open in tonk ↗", Look::Main, context.in_tonk())
}

#[cfg(test)]
mod tests;
