//! The relations a document may name: those its branch holds a concept of,
//! and those it declares itself.

use std::collections::{BTreeMap, BTreeSet};
use std::pin::pin;

use dialog_corpus::Selector;
use dialog_notation::live::Reader;
use dialog_notation::phase::{Claim, Type};
use dialog_notation::{Segment, Syntax, parse_document};
use dialog_query::Value;
use dialog_query::rule::statement::{on_attr, on_entity, reads_attr, trigger_attr};
use dialog_repository::Branch;
use futures_util::StreamExt as _;

use crate::env::Opened;
pub(crate) use tonk_document::names::Concept as Known;
use tonk_document::names::concepts;

/// The concepts known here, by short name: `todo/title`. A name two peers
/// gave to two concepts has both.
#[derive(Debug, Default)]
pub(crate) struct Names {
    known: BTreeMap<String, Vec<Known>>,
    /// Those a rule answers as a command.
    commands: BTreeSet<String>,
}

impl Names {
    /// The concepts `opened`'s branch holds, and over them those `text`
    /// declares: a name a document declares is that declaration's in it.
    pub async fn of<O: Opened>(text: &str, opened: Option<&O>) -> Self {
        let mut names = match opened {
            // Where the branch cannot be read, the diagnostics say so.
            Some(opened) => concepts(opened.branch(), opened.env())
                .await
                .unwrap_or_default(),
            None => BTreeMap::new(),
        };
        let mut declared: BTreeMap<String, Vec<Known>> = BTreeMap::new();
        let parsed = parse_document(text);
        for (at, form) in parsed.trees.iter().enumerate() {
            let (form, said) = match form {
                Syntax::Said(form, said) => (&**form, said.as_slice()),
                form => (form, &[][..]),
            };
            let Ok(claim) = Claim::read(form) else {
                continue;
            };
            let described = said.iter().filter(|said| said.key == "description");
            let mut described = described.flat_map(|said| &said.values);
            let described = described.find_map(|value| match value {
                Syntax::Constant(Value::String(text)) => Some(text.clone()),
                _ => None,
            });
            let comments = parsed.written.comments(&[Segment::Item(at)]);
            let above: Vec<&str> = comments.iter().map(|comment| comment.said()).collect();
            let above = above.join("\n").trim().to_string();
            let name = bare(&claim.name).to_string();
            // Where it has no `@description`, the comment above it: a
            // branch keeps no comment.
            declared.entry(name).or_default().push(Known {
                description: described.or_else(|| (!above.is_empty()).then_some(above)),
                claim,
            });
        }
        names.extend(declared);
        let answered = match opened {
            Some(opened) => answered(opened.branch(), opened.env()).await,
            None => BTreeSet::new(),
        };
        // One the text itself sends or answers is a command as well.
        let written: BTreeSet<&str> = words(text).filter_map(|word| sent(word)).collect();
        let commands = names.iter().filter(|(name, known)| {
            written.contains(name.as_str())
                || known
                    .iter()
                    .any(|known| answered.contains(&known.claim.the))
        });
        let commands = commands.map(|(name, _)| name.clone()).collect();
        Names {
            known: names,
            commands,
        }
    }

    /// What the word `:todo/title` names, whichever channel it says.
    pub fn named(&self, word: &str) -> &[Known] {
        let name = word.strip_prefix(':').map(bare);
        name.and_then(|name| self.known.get(name))
            .map_or(&[], Vec::as_slice)
    }

    /// Every concept, by its short name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &[Known])> {
        self.known.iter().map(|(name, known)| (&**name, &**known))
    }

    /// Those of them that are sent as commands, by the short name without its
    /// `!`.
    pub fn commands(&self) -> impl Iterator<Item = (&str, &[Known])> {
        self.iter()
            .filter(|(name, _)| self.commands.contains(*name))
    }
}

/// The words of `text`, as far as a command's name goes.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '{' | '}' | '[' | ']'))
}

/// The short name of the command `word` sends: `todo/add` of `:todo/add!`.
fn sent(word: &str) -> Option<&str> {
    word.strip_prefix(':')?.strip_suffix('!')
}

/// The attributes of the commands the rules of `branch` answer. None where the
/// branch cannot be read, which the diagnostics say.
async fn answered<E: Reader>(branch: &Branch, env: &E) -> BTreeSet<String> {
    let rules = Selector::new().the(trigger_attr());
    let Ok(rules) = branch.claims().select(rules).perform(env).await else {
        return BTreeSet::new();
    };
    let triggers = rules.filter_map(async |rule| match rule.ok()?.value() {
        Ok(Value::Symbol(the)) => Some(the.to_string()),
        _ => None,
    });
    triggers.collect().await
}

/// `name` with neither the star nor the `!` a use of it may have.
fn bare(name: &str) -> &str {
    name.trim_end_matches(['*', '!'])
}

/// The type of `known`'s value, as a concept writes it.
pub(crate) fn kind(known: &Known) -> String {
    let form = known.claim.value_form();
    form.map_or_else(|| known.claim.value.form().to_string(), ToString::to_string)
}

/// The members of a record `kind` is, each with its type.
pub(crate) fn members(kind: &Type) -> Vec<(&str, String)> {
    let Type::Record(members) = kind else {
        return Vec::new();
    };
    let each = members.iter().map(|(name, field)| {
        let kind = field.kind.form().to_string();
        let kind = match field.optional {
            true => format!("(option {kind})"),
            false => kind,
        };
        (name.as_str(), kind)
    });
    each.collect()
}

/// Whether a rule on `branch` reads the command kept as `attribute`. Where
/// the branch cannot be read, one is taken to: nothing is said of what is
/// not known.
pub(crate) async fn reads<E: Reader>(branch: &Branch, attribute: &str, env: &E) -> bool {
    let on = attribute.parse::<dialog_corpus::Relation>().ok();
    let Some(on) = on.as_ref().and_then(on_entity) else {
        return true;
    };
    for index in [on_attr(), reads_attr()] {
        let rules = Selector::new().the(index).is(Value::Entity(on.clone()));
        let Ok(rules) = branch.claims().select(rules).perform(env).await else {
            return true;
        };
        if pin!(rules).next().await.is_some() {
            return true;
        }
    }
    false
}
