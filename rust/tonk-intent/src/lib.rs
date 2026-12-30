//! The command palette's glue between tonk's data and `tonk-lingo`.
//!
//! What commands declare — the words that say them, their members, and the
//! role a member plays — and the values rules derived for their entity
//! members come in as [`Source`]s; this crate joins them into a
//! [`tonk_lingo::Registry`], parses the input, and answers with ranked
//! proposals, each carrying the invocation that runs it.
//!
//! Nothing here reads a store. `intent/suggest` (in `dialog-reactor`)
//! reads the branch and calls in here, so the page asks one query and gets
//! readings back.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::json;
use tonk_lingo::{
    Argument, Candidate, Context, Grammar, Memory, Noun, Parse, Registry, SegmentKind, Value, Verb,
    parse,
};

/// A subscription row as the bridge delivers it: the matched entity and
/// its projected fields. A cardinality-many field arrives as one row per
/// value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Row {
    /// The matched entity.
    pub this: String,
    /// Field values by term name.
    #[serde(default)]
    pub fields: BTreeMap<String, serde_json::Value>,
}

impl Row {
    fn text(&self, field: &str) -> Option<&str> {
        self.fields.get(field).and_then(serde_json::Value::as_str)
    }
}

/// A command a branch declares, and what the palette knows of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Command {
    /// Its relation, as an entity: what a choice and an intent name.
    pub this: String,
    /// Its name, as an invocation says it: `:space/publish`.
    pub name: String,
    /// The words that say it.
    pub words: Vec<String>,
    /// The members of its record.
    pub members: Vec<Member>,
}

/// A member of a command's record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Member {
    /// Its name.
    pub name: String,
    /// The role it plays (`object`, `goal`, …, `now`). One with none is not
    /// said in the palette.
    pub role: Option<String>,
    /// Whether it is an entity, which typed text is not.
    pub entity: bool,
    /// Whether the command can be sent without it.
    pub optional: bool,
}

/// A value a rule derived for a command's member from where the palette was
/// opened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Derived {
    /// The command, as [`Command::this`].
    pub command: String,
    /// The member's name.
    pub member: String,
    /// The entity.
    pub value: String,
    /// What a person calls it, where the rule says.
    #[serde(default)]
    pub label: Option<String>,
}

/// Everything read from one branch.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Source {
    /// The routing context the commands came from (`main@did:key:…`), echoed
    /// on each proposal so its command is sent on the same branch.
    pub branch: String,
    /// The commands that have words.
    #[serde(default)]
    pub commands: Vec<Command>,
    /// What rules derived for their members. A member with any becomes a
    /// noun of its own, whose candidates are these.
    #[serde(default)]
    pub derived: Vec<Derived>,
}

/// One keystroke's worth of input.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// What was typed.
    pub input: String,
    /// How many proposals to return.
    #[serde(default = "default_max")]
    pub max: usize,
    /// Where the palette was opened.
    #[serde(default)]
    pub context: Context,
    /// What the page shows, most specific first: the entity its route
    /// names (the notebook of a notebook's page), then its space. An
    /// entity field defaults to the first of these that rules derived for
    /// it, and otherwise waits to be named.
    #[serde(default)]
    pub shown: Vec<String>,
    /// The branches read.
    #[serde(default)]
    pub sources: Vec<Source>,
    /// Suggestion memory: `intent/choice` rows, one per command run
    /// from the palette, with `command` (the command entity) and `input`
    /// (the words typed for its verb, "" when none were).
    #[serde(default)]
    pub memory: Vec<Row>,
    /// What filled entity fields before: `intent/pick` rows, one per
    /// entity a command run from the palette was given, with `command`,
    /// `value` (the entity) and `time` (milliseconds). Ranks the values
    /// listed for an argument nothing was typed for.
    #[serde(default)]
    pub picks: Vec<Row>,
    /// The moment of the keystroke, in milliseconds, for arguments in the
    /// `now` role. The caller's clock, so parsing stays a pure function.
    #[serde(default)]
    pub now: Option<f64>,
}

/// The role nothing typed fills: the moment the command is run, for the
/// nonce fields that keep two runs of a command distinct (a click's
/// `.timeStamp`, for a button).
const NOW: &str = "now";

/// Display order for a verb's arguments.
const ROLES: [&str; 9] = [
    "object",
    "goal",
    "source",
    "location",
    "time",
    "instrument",
    "format",
    "modifier",
    "alias",
];

fn default_max() -> usize {
    8
}

/// A ranked parse, ready to show and to run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    /// The branch to send the command on.
    pub branch: String,
    /// The command entity.
    pub command: String,
    /// The parse.
    pub parse: Parse,
    /// The invocation that runs it, `{"command": ":space/publish",
    /// "record": {…}}`; `None` while a member it needs is empty.
    pub claim: Option<serde_json::Value>,
    /// The kind of thing each role takes, by role, for arguments that take
    /// an entity: the member's word ("space", "member"). Typed
    /// text has none. What lets a view say which parts are nouns.
    #[serde(default)]
    pub nouns: BTreeMap<String, String>,
    /// What the input reads as if this parse were taken as typed so far:
    /// the input, followed by the rest of the verb, its filled arguments,
    /// and the delimiter of the first empty one. `None` unless it extends
    /// the input as typed, so it can be shown ahead of the cursor and
    /// typed over.
    #[serde(default)]
    pub completion: Option<String>,
    /// Whether this reading is one of the values listed for an argument
    /// nothing was typed for. A listed reading has no claim: taking it
    /// types its completion, and what that says is run.
    #[serde(default)]
    pub listed: bool,
}

/// Proposals scoring below this fraction of the best one are not shown:
/// a reading that only fits by taking the input as some argument's text
/// ("rename Home to [ren]") ranks an order of magnitude below the reading
/// it is a prefix of.
const RELEVANCE: f64 = 0.5;

/// How long it takes a pick to count half as much as one made now: a
/// week, in milliseconds.
const HALF_LIFE: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;

/// Separates a branch from a command in a verb id, so one command
/// declared on two branches stays two verbs.
const JOIN: char = '\u{1f}';

/// Parse `request.input` against the rows in `request` and return the
/// best proposals, best first.
pub fn propose(request: &Request) -> Vec<Proposal> {
    let mut registry = registry(&request.sources);
    let commands = commands(&request.sources);
    defaults(&mut registry, &request.shown);
    let memory = memory(&request.memory, &registry);
    let context = labelled(&request.context, &registry);
    let proposals = parse(
        &Grammar::english(),
        &registry,
        &memory,
        &context,
        &request.input,
        request.max,
    )
    .into_iter()
    .map(|parse| {
        let (branch, command) = parse
            .verb
            .split_once(JOIN)
            .map(|(branch, command)| (branch.to_owned(), command.to_owned()))
            .unwrap_or_default();
        let claim =
            (commands.get(&parse.verb)).and_then(|command| claim(&parse, command, request.now));
        let nouns = registry
            .verbs
            .iter()
            .find(|verb| verb.id == parse.verb)
            .map(|verb| {
                verb.arguments
                    .iter()
                    .filter(|argument| matches!(argument.noun, Noun::Concept(_)))
                    .map(|argument| (argument.role.clone(), argument.label.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let completion = completion(&request.input, &parse);
        Proposal {
            branch,
            command,
            parse,
            claim,
            nouns,
            completion,
            listed: false,
        }
    })
    .scan(None, |best: &mut Option<f64>, proposal| {
        let best = *best.get_or_insert(proposal.parse.score);
        Some((proposal.parse.score >= best * RELEVANCE).then_some(proposal))
    })
    .flatten()
    .collect();
    list(request, &registry, proposals)
}

/// When every reading is of one command and its best stops at an entity
/// argument nothing was typed for, the values that argument can take,
/// one reading each, in place of that reading: what typing on would only
/// narrow down. Most picked first, a recent pick counting more, then by
/// label. With readings of several commands, which one is meant comes
/// first, so they stay as they are.
fn list(request: &Request, registry: &Registry, mut proposals: Vec<Proposal>) -> Vec<Proposal> {
    let Some(best) = proposals.first() else {
        return proposals;
    };
    if request.input.trim().is_empty()
        || proposals
            .iter()
            .any(|proposal| proposal.parse.verb != best.parse.verb)
    {
        return proposals;
    }
    let Some(verb) = registry
        .verbs
        .iter()
        .find(|verb| verb.id == best.parse.verb)
    else {
        return proposals;
    };
    // The argument the completion stops at: the first one shown empty.
    let Some(missing) = best
        .parse
        .display
        .iter()
        .position(|segment| segment.kind == SegmentKind::Missing)
    else {
        return proposals;
    };
    let role = best.parse.display[missing].role.clone();
    let Some(argument) = verb
        .arguments
        .iter()
        .find(|argument| Some(&argument.role) == role.as_ref())
    else {
        return proposals;
    };
    let Noun::Concept(concept) = &argument.noun else {
        return proposals;
    };
    let candidates = registry.candidates(concept);
    if candidates.is_empty() {
        return proposals;
    }

    let mut ranked: Vec<(f64, &Candidate)> = candidates
        .iter()
        .map(|candidate| (picked(request, &best.command, &candidate.entity), candidate))
        .collect();
    ranked.sort_by(|(a, a_candidate), (b, b_candidate)| {
        b.total_cmp(a)
            .then_with(|| a_candidate.label.cmp(&b_candidate.label))
    });
    let best = proposals.remove(0);
    let listed: Vec<Proposal> = ranked
        .into_iter()
        .take(request.max.max(1))
        .map(|(_, candidate)| {
            let mut proposal = best.clone();
            if let Some(filled) = proposal
                .parse
                .arguments
                .iter_mut()
                .find(|filled| filled.role == argument.role)
            {
                filled.text = candidate.label.clone();
                filled.value = Some(Value::Entity(candidate.entity.clone()));
            }
            let segment = &mut proposal.parse.display[missing];
            segment.kind = SegmentKind::Argument;
            segment.text = candidate.label.clone();
            proposal.completion = completion(&request.input, &proposal.parse);
            proposal.claim = None;
            proposal.listed = true;
            proposal
        })
        .collect();
    listed.into_iter().chain(proposals).collect()
}

/// How much `entity` was picked for `command` before: each pick counts
/// one when made at `request.now`, half that a [`HALF_LIFE`] earlier.
/// Without a clock, every pick counts one.
fn picked(request: &Request, command: &str, entity: &str) -> f64 {
    request
        .picks
        .iter()
        .filter(|pick| pick.text("command") == Some(command) && pick.text("value") == Some(entity))
        .map(|pick| {
            let time = pick.fields.get("time").and_then(serde_json::Value::as_f64);
            match (request.now, time) {
                (Some(now), Some(time)) => 0.5_f64.powf((now - time).max(0.0) / HALF_LIFE),
                _ => 1.0,
            }
        })
        .sum()
}

/// What can be done without saying more: every verb whose parse, from
/// its name alone, is complete — its other arguments filled by defaults
/// and the clock. One proposal per verb, under its longest name (the most
/// descriptive), most chosen first and then by name. The palette's empty
/// state, where a menu would be.
pub fn menu(request: &Request) -> Vec<Proposal> {
    let mut registry = registry(&request.sources);
    defaults(&mut registry, &request.shown);
    let memory = memory(&request.memory, &registry);
    let mut items: Vec<(u32, String, Proposal)> = Vec::new();
    for verb in &registry.verbs {
        let Some(name) = verb.names.iter().max_by_key(|name| name.chars().count()) else {
            continue;
        };
        let probe = Request {
            input: name.clone(),
            max: 20,
            ..request.clone()
        };
        if let Some(mut proposal) = propose(&probe)
            .into_iter()
            .find(|proposal| proposal.parse.verb == verb.id && proposal.claim.is_some())
        {
            proposal.completion = None;
            items.push((memory.score("", &verb.id), name.clone(), proposal));
        }
    }
    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    items.into_iter().map(|(_, _, proposal)| proposal).collect()
}

/// The parse read back as text: its verb, the filled arguments with their
/// delimiters, then the delimiter of the first empty argument, ready for
/// its value. Offered only where it extends `input` as typed (ignoring
/// case), with the typed part kept as the person typed it.
fn completion(input: &str, parse: &Parse) -> Option<String> {
    let mut text = String::new();
    let mut pending: Option<&str> = None;
    for segment in &parse.display {
        match segment.kind {
            SegmentKind::Missing => {
                if let Some(delimiter) = pending.take() {
                    push_word(&mut text, delimiter);
                }
                text.push(' ');
                break;
            }
            SegmentKind::Delimiter => {
                if let Some(delimiter) = pending.replace(&segment.text) {
                    push_word(&mut text, delimiter);
                }
            }
            SegmentKind::Verb | SegmentKind::Argument => {
                if let Some(delimiter) = pending.take() {
                    push_word(&mut text, delimiter);
                }
                push_word(&mut text, &segment.text);
            }
        }
    }
    let typed = input.chars().count();
    let lower = |text: &str| text.to_lowercase();
    let head: String = text.chars().take(typed).collect();
    (typed > 0 && text.chars().count() > typed && lower(&head) == lower(input))
        .then(|| format!("{input}{}", text.chars().skip(typed).collect::<String>()))
}

fn push_word(text: &mut String, word: &str) {
    if !text.is_empty() && !text.ends_with(' ') {
        text.push(' ');
    }
    text.push_str(word);
}

/// The context with each entity given the text a person reads for it:
/// a page knows which entity it shows, not how that entity is labelled,
/// and an anaphor substituted by an unlabelled entity would read as "".
fn labelled(context: &Context, registry: &Registry) -> Context {
    let label = |selection: &Option<tonk_lingo::Selection>| {
        selection.clone().map(|mut selection| {
            if selection.text.is_empty()
                && let Some(entity) = &selection.entity
                && let Some(candidate) = registry
                    .candidates
                    .values()
                    .flatten()
                    .find(|candidate| &candidate.entity == entity)
            {
                selection.text = candidate.label.clone();
            }
            selection
        })
    };
    Context {
        selection: label(&context.selection),
        this: label(&context.this),
    }
}

/// The id of `command` as a verb of `source`.
fn verb_id(source: &Source, command: &Command) -> String {
    format!("{}{JOIN}{}", source.branch, command.this)
}

/// The commands of every source, by the id of their verb.
fn commands(sources: &[Source]) -> BTreeMap<String, &Command> {
    let commands = sources.iter().flat_map(|source| {
        let commands = source.commands.iter();
        commands.map(move |command| (verb_id(source, command), command))
    });
    commands.collect()
}

/// Every source's commands and what was derived for them, as the parser
/// takes them.
fn registry(sources: &[Source]) -> Registry {
    let mut registry = Registry::default();
    for source in sources {
        for command in &source.commands {
            let id = verb_id(source, command);
            let mut arguments = Vec::new();
            // Arguments are shown in the grammar's order, object first, and
            // one per role, as in Ubiquity.
            for role in ROLES {
                let mut members = command.members.iter();
                let Some(member) = members.find(|member| member.role.as_deref() == Some(role))
                else {
                    continue;
                };
                // An entity member takes only what rules derive for it: typed
                // text is no entity. Its candidates are its own noun.
                let noun = if member.entity {
                    let key = format!("{id}{JOIN}{}", member.name);
                    let candidates = candidates(source, command, member);
                    if !candidates.is_empty() {
                        registry.candidates.insert(key.clone(), candidates);
                    }
                    Noun::Concept(key)
                } else {
                    Noun::Text
                };
                arguments.push(Argument {
                    role: role.to_owned(),
                    field: member.name.clone(),
                    noun,
                    // An empty argument shows the member's own name.
                    label: member.name.clone(),
                });
            }
            let mut names = command.words.clone();
            names.sort();
            names.dedup();
            registry.verbs.push(Verb {
                id,
                names,
                arguments,
            });
        }
    }
    registry
}

/// What rules derived for `member` of `command`, each once, by the label it
/// was derived with, else by its entity.
fn candidates(source: &Source, command: &Command, member: &Member) -> Vec<Candidate> {
    let derived = source
        .derived
        .iter()
        .filter(|derived| derived.command == command.this && derived.member == member.name);
    let mut candidates: BTreeMap<&str, Option<&str>> = BTreeMap::new();
    for derived in derived {
        let label = derived.label.as_deref().map(str::trim);
        let held = candidates.entry(&derived.value).or_default();
        *held = held.or(label.filter(|label| !label.is_empty()));
    }
    let candidate = |(value, label): (&str, Option<&str>)| Candidate {
        entity: value.to_owned(),
        label: label.unwrap_or(value).to_owned(),
    };
    candidates.into_iter().map(candidate).collect()
}

/// Each entity member's default: the first thing the page shows that rules
/// derived for it. Nothing else fills a field unasked: of several values,
/// and even of one (a space's only member, for "expel"), which is meant is
/// for the user to say.
fn defaults(registry: &mut Registry, shown: &[String]) {
    let picked: Vec<(String, Candidate)> = registry
        .candidates
        .iter()
        .filter_map(|(key, candidates)| {
            shown.iter().find_map(|entity| {
                candidates
                    .iter()
                    .find(|candidate| &candidate.entity == entity)
                    .map(|candidate| (key.clone(), candidate.clone()))
            })
        })
        .collect();
    registry.defaults.extend(picked);
}

/// Count the choices: each one reinforces its command's verbs, on every
/// branch that declares the command, for the words typed and overall.
/// A choice is a fact, not a counter, so two devices choosing at once
/// both count.
fn memory(rows: &[Row], registry: &Registry) -> Memory {
    let mut memory = Memory::default();
    for row in rows {
        let Some(command) = row.text("command") else {
            continue;
        };
        let input = row.text("input");
        for verb in &registry.verbs {
            if verb.id.split_once(JOIN).map(|(_, id)| id) == Some(command) {
                memory.remember(input, &verb.id);
            }
        }
    }
    memory
}

/// The invocation of `command` that `parse` says, by its name and its record.
/// Only for a complete one: a command without a member it needs is not sent.
fn claim(parse: &Parse, command: &Command, now: Option<f64>) -> Option<serde_json::Value> {
    let mut record = serde_json::Map::new();
    for filled in &parse.arguments {
        let value = match filled.value.as_ref()? {
            Value::Entity(entity) => entity,
            Value::Text(text) => text,
        };
        record.insert(filled.field.clone(), json!(value));
    }
    for member in &command.members {
        if member.role.as_deref() == Some(NOW) {
            record.insert(member.name.clone(), json!(now?));
        }
    }
    let missing = |member: &Member| !member.optional && !record.contains_key(&member.name);
    if command.members.iter().any(missing) {
        return None;
    }
    Some(json!({ "command": command.name, "record": record }))
}

#[cfg(test)]
mod tests;
