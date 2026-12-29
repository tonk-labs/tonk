//! The command palette's glue between tonk's data and `tonk-lingo`.
//!
//! What commands declare — their names (`action:`) and the role each
//! field plays (`role:`), with the attributes those fields name — what
//! rules derived for their entity fields, and the rows and `label` facet
//! of the concepts that label those values come in as [`Source`]s; this
//! crate joins them into a [`tonk_lingo::Registry`], parses the input,
//! and answers with ranked proposals, each carrying the transient claim
//! that runs it.
//!
//! Nothing here reads a store. `intent/suggest` (in `dialog-reactor`)
//! reads the rows with ordinary concept queries and calls in here, so the
//! page asks one query and gets readings back.

use std::collections::{BTreeMap, BTreeSet};

use ipld_core::ipld::Ipld;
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

/// A noun concept's rows and the `label` facet that renders them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConceptRows {
    /// The concept's `label` view template, when it has one.
    #[serde(default)]
    pub label: Option<String>,
    /// The concept's rows.
    #[serde(default)]
    pub rows: Vec<Row>,
}

/// Everything read from one branch.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Source {
    /// The routing context the rows came from (`main@did:key:…`), echoed
    /// on each proposal so its claim is transacted on the same branch.
    pub branch: String,
    /// `intent/action` rows: `this` is the command, `name` a word for it.
    #[serde(default)]
    pub verbs: Vec<Row>,
    /// The fields commands declare a role for: `command`, `field` (the
    /// field's attribute entity) and `role` (`object`, `goal`, …, `now`).
    #[serde(default)]
    pub arguments: Vec<Row>,
    /// Attribute rows for argument fields: `id` (the selector) and
    /// `type` (the value type).
    #[serde(default)]
    pub attributes: Vec<Row>,
    /// Concepts with a `label` facet, by entity: what labels the values
    /// rules derive.
    #[serde(default)]
    pub concepts: BTreeMap<String, ConceptRows>,
    /// Values rules derived for a command's fields from where the palette
    /// was opened: `command` (the command entity), `field` (the field's
    /// attribute entity), `value` (the derived entity) and, when known,
    /// `label`. A field with any becomes a noun of its own, whose
    /// candidates are these (and its concept's rows, so another one can
    /// still be named) and whose default is the first.
    #[serde(default)]
    pub fragments: Vec<Row>,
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
    /// The branch to transact the claim on.
    pub branch: String,
    /// The command entity.
    pub command: String,
    /// The parse.
    pub parse: Parse,
    /// The transact request that runs it; `None` while an argument is
    /// empty.
    pub claim: Option<serde_json::Value>,
    /// The kind of thing each role takes, by role, for arguments whose
    /// noun is a concept: the concept's word ("space", "member"). Typed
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

/// A field's command-side facts: its selector and value type.
#[derive(Debug, Clone)]
struct Field {
    selector: String,
    kind: String,
}

/// What the parser does not see but the claim needs: the fields each verb
/// fills without the text, and every argument field's selector and type.
#[derive(Debug, Default)]
struct Fields {
    fields: BTreeMap<String, Field>,
    now: BTreeMap<String, Vec<Field>>,
}

/// Parse `request.input` against the rows in `request` and return the
/// best proposals, best first.
pub fn propose(request: &Request) -> Vec<Proposal> {
    let (mut registry, fields) = registry(&request.sources);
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
        let claim = claim(&parse, &fields, request.now);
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
    let (mut registry, _) = registry(&request.sources);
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

/// Join every source's rows into one registry, and remember each
/// argument field's selector and type for building claims.
fn registry(sources: &[Source]) -> (Registry, Fields) {
    let mut registry = Registry::default();
    let mut fields = Fields::default();
    // Candidates already taken, per concept: a row on two branches is
    // offered once.
    let mut seen: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    // Fields with derived values: their own noun, and the values.
    let mut derivations: Vec<(String, Vec<Candidate>)> = Vec::new();
    for source in sources {
        let attributes: BTreeMap<&str, Field> = source
            .attributes
            .iter()
            .filter_map(|row| {
                Some((
                    row.this.as_str(),
                    Field {
                        selector: row.text("id")?.to_owned(),
                        kind: row.text("type").unwrap_or("Text").to_owned(),
                    },
                ))
            })
            .collect();
        let mut names: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for row in &source.verbs {
            if let Some(name) = row.text("name") {
                let words = names.entry(row.this.as_str()).or_default();
                if !words.iter().any(|word| word == name) {
                    words.push(name.to_owned());
                }
            }
        }

        for (command, mut words) in names {
            words.sort();
            let id = format!("{}{JOIN}{command}", source.branch);
            let mut arguments = Vec::new();
            let mut seen = BTreeSet::new();
            for row in source
                .arguments
                .iter()
                .filter(|row| row.text("command") == Some(command))
            {
                let (Some(field), Some(role)) = (
                    row.text("field").and_then(|field| attributes.get(field)),
                    row.text("role")
                        .filter(|role| ROLES.contains(role) || *role == NOW),
                ) else {
                    continue;
                };
                if role == NOW {
                    fields
                        .now
                        .entry(id.clone())
                        .or_default()
                        .push(field.clone());
                    continue;
                }
                // One argument per role, as in Ubiquity.
                if !seen.insert(role) {
                    continue;
                }
                // An empty argument shows the field's own name.
                let label = field_name(&field.selector).to_owned();
                let attribute = row.text("field");
                let derived: Vec<Candidate> = source
                    .fragments
                    .iter()
                    .filter(|fragment| {
                        fragment.text("command") == Some(command)
                            && fragment.text("field") == attribute
                    })
                    .filter_map(|fragment| {
                        let value = fragment.text("value")?;
                        Some(Candidate {
                            entity: value.to_owned(),
                            label: fragment.text("label").unwrap_or_default().to_owned(),
                        })
                    })
                    .collect();
                // An entity field takes only what rules derive for it:
                // typed text is no entity. Its candidates are its own noun.
                let noun = if dialog_corpus::ValueDataType::named(&field.kind)
                    == Some(dialog_corpus::ValueDataType::Entity)
                {
                    let key = format!("{id}{JOIN}{}", field.selector);
                    if !derived.is_empty() {
                        derivations.push((key.clone(), derived));
                    }
                    Noun::Concept(key)
                } else {
                    Noun::Text
                };
                arguments.push(Argument {
                    role: role.to_owned(),
                    field: field.selector.clone(),
                    noun,
                    label,
                });
                fields.fields.insert(field.selector.clone(), field.clone());
            }
            // Rows arrive in no particular order; show arguments in the
            // grammar's order, object first.
            arguments.sort_by_key(|argument| {
                ROLES
                    .iter()
                    .position(|role| *role == argument.role)
                    .unwrap_or(ROLES.len())
            });
            registry.verbs.push(Verb {
                id,
                names: words,
                arguments,
            });
        }

        for (concept, rows) in &source.concepts {
            let seen = seen.entry(concept.clone()).or_default();
            let candidates = registry.candidates.entry(concept.clone()).or_default();
            for candidate in candidates_of(rows) {
                if seen.insert(candidate.entity.clone()) {
                    candidates.push(candidate);
                }
            }
        }
    }
    // Every labelled row, by entity: what shows a derived value.
    let labels: BTreeMap<String, String> = registry
        .candidates
        .values()
        .flatten()
        .map(|row| (row.entity.clone(), row.label.clone()))
        .collect();
    for (key, derived) in derivations {
        // A derived value is shown by the label of the row it is, when it
        // is one; otherwise by what was derived with it, or the entity.
        let mut seen = BTreeSet::new();
        let derived: Vec<Candidate> = derived
            .into_iter()
            .filter(|candidate| seen.insert(candidate.entity.clone()))
            .map(|mut candidate| {
                if let Some(label) = labels.get(&candidate.entity) {
                    candidate.label = label.clone();
                } else if candidate.label.is_empty() {
                    candidate.label = candidate.entity.clone();
                }
                candidate
            })
            .collect();
        registry.candidates.insert(key, derived);
    }
    (registry, fields)
}

/// Each entity field's default: the first thing the page shows that rules
/// derived for it. Nothing else fills a field unasked: of several values,
/// and even of one (a space's only member, for "expel"), which is meant is
/// for the user to say.
fn defaults(registry: &mut Registry, shown: &[String]) {
    let picked: Vec<(String, Candidate)> = registry
        .candidates
        .iter()
        // A field's own noun; a concept's rows are only what labels values.
        .filter(|(key, _)| key.contains(JOIN))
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

/// The name half of a `domain/name` selector.
fn field_name(selector: &str) -> &str {
    selector.rsplit('/').next().unwrap_or(selector)
}

/// A concept's rows as candidates, each labelled by rendering the
/// concept's `label` facet with the row — the template `<tonk-display
/// view=label>` would render — and reading its text.
fn candidates_of(concept: &ConceptRows) -> Vec<Candidate> {
    let segments = concept.label.as_deref().map(tonk_template::parse_segments);
    let mut seen = BTreeSet::new();
    concept
        .rows
        .iter()
        .filter(|row| seen.insert(row.this.clone()))
        .filter_map(|row| {
            let label = match &segments {
                Some(segments) => {
                    let fields: BTreeMap<String, Ipld> = row
                        .fields
                        .iter()
                        .map(|(name, value)| (name.clone(), ipld(value)))
                        .collect();
                    text(&tonk_template::render_segments(
                        segments, &row.this, &fields,
                    ))
                }
                None => row
                    .fields
                    .values()
                    .find_map(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            };
            (!label.is_empty()).then(|| Candidate {
                entity: row.this.clone(),
                label,
            })
        })
        .collect()
}

fn ipld(value: &serde_json::Value) -> Ipld {
    match value {
        serde_json::Value::Null => Ipld::Null,
        serde_json::Value::Bool(value) => Ipld::Bool(*value),
        serde_json::Value::Number(number) => number
            .as_i64()
            .map(|n| Ipld::Integer(i128::from(n)))
            .unwrap_or_else(|| Ipld::Float(number.as_f64().unwrap_or_default())),
        serde_json::Value::String(value) => Ipld::String(value.clone()),
        serde_json::Value::Array(values) => Ipld::List(values.iter().map(ipld).collect()),
        serde_json::Value::Object(map) => Ipld::Map(
            map.iter()
                .map(|(key, value)| (key.clone(), ipld(value)))
                .collect(),
        ),
    }
}

/// Rendered template → the text a person reads: tags dropped, entities
/// decoded, whitespace collapsed.
fn text(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let out = out
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");
    out.split_whitespace().collect::<Vec<_>>().join(" ")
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

/// The transact request that asserts the parse's command, with its
/// fields' own selectors, as the FAB's inline claims do. Only for a
/// complete parse: a command missing a field matches nothing.
fn claim(parse: &Parse, fields: &Fields, now: Option<f64>) -> Option<serde_json::Value> {
    let mut with = serde_json::Map::new();
    let mut parameters = serde_json::Map::new();
    for filled in &parse.arguments {
        let field = fields.fields.get(&filled.field)?;
        let key = field_name(&field.selector).to_owned();
        let value = match filled.value.as_ref()? {
            Value::Entity(entity) => entity.clone(),
            Value::Text(text) => text.clone(),
        };
        with.insert(
            key.clone(),
            json!({ "the": field.selector, "as": field.kind }),
        );
        parameters.insert(key, json!(value));
    }
    for field in fields.now.get(&parse.verb).into_iter().flatten() {
        let key = field_name(&field.selector).to_owned();
        with.insert(
            key.clone(),
            json!({ "the": field.selector, "as": field.kind }),
        );
        parameters.insert(key, json!(now?));
    }
    Some(json!({
        "claims": [{
            "op": "assert",
            "application": {
                "predicate": { "kind": "transient", "concept": { "with": with } },
                "parameters": parameters
            }
        }]
    }))
}

#[cfg(test)]
mod tests;
