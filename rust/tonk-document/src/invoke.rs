//! A command a page's script sends by name, as the document that sends it.
//!
//! A script says `:space/create` and the record's members as it has them. What
//! each is, a text or an entity, a whole number or a float, is what the branch
//! declares of the command, never what the value looks like: a title that reads
//! as an entity's name stays a text.

use dialog_notation::phase::Claim;
use dialog_notation::phase::claim::{Field, Type};
use dialog_notation::{Syntax, parse};
use dialog_query::{Entity, Value};
use serde_json::{Map, Value as Json};
use tonk_worker_api::Invocation;

/// Why a command is not sent.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NotSent {
    /// It is no name of a command.
    #[error(
        "`{0}` names no command: it is named as the library declares it, `:space/create`, without \
         its `!`"
    )]
    Name(String),
    /// The branch declares no such command.
    #[error("no command `{0}` with a record is declared here")]
    Undeclared(String),
    /// A member the command doesn't have.
    #[error("the command `{command}` has no member `:{member}`, but {}", listed(.has))]
    Unknown {
        /// The command.
        command: String,
        /// The member the record has.
        member: String,
        /// The members the command has.
        has: Vec<String>,
    },
    /// A member it needs and wasn't given.
    #[error("the command `{command}` needs its member `:{member}`, {kind}")]
    Missing {
        /// The command.
        command: String,
        /// The member.
        member: String,
        /// Its type.
        kind: String,
    },
    /// A value that isn't of the member's type.
    #[error("`:{member}` of `{command}` is {kind}, and {value} is none")]
    Unfit {
        /// The command.
        command: String,
        /// The member.
        member: String,
        /// Its type.
        kind: String,
        /// The value given, as JSON.
        value: String,
    },
    /// The command's own name is no entity.
    #[error("`{0}` is no entity to send a command as")]
    This(String),
}

fn listed(members: &[String]) -> String {
    let members: Vec<String> = members.iter().map(|name| format!("`:{name}`")).collect();
    members.join(", ")
}

/// The short name of the command `invocation` sends: `space/create`.
pub fn name(invocation: &Invocation) -> Result<&str, NotSent> {
    let command = invocation.command.as_str();
    command
        .strip_prefix(':')
        .filter(|name| name.contains('/') && !name.contains(['.', '!', '*', ' ']))
        .ok_or_else(|| NotSent::Name(command.to_string()))
}

/// The document that sends `invocation`, by what the branch it is sent on
/// `declared` under its [`name`] ([`named`](crate::names::named)).
pub fn document(declared: &[Claim], invocation: &Invocation) -> Result<String, NotSent> {
    let command = invocation.command.as_str();
    let name = name(invocation)?;
    let this = entity(&invocation.this).ok_or_else(|| NotSent::This(invocation.this.clone()))?;

    // Two peers may each have declared the name. The one the record fits is
    // meant; where it fits none, the first says why.
    let mut refused = None;
    for claim in declared {
        let Type::Record(members) = &claim.value else {
            continue;
        };
        match record(command, members, &invocation.record) {
            Ok(record) => {
                let sent = vec![this.clone(), keyword(&format!("{name}!")), record];
                let mut forms = vec![assert(sent)];
                if let Some(at) = invocation.followed_at {
                    let concept = claim.refers();
                    let concept = entity(&concept).ok_or(NotSent::This(concept))?;
                    let at = Syntax::Constant(Value::Float(at));
                    for (relation, value) in [("invoked-at", at), ("concept", concept)] {
                        forms.push(assert(vec![
                            this.clone(),
                            keyword(&format!("command/{relation}")),
                            value,
                            keyword("in"),
                            keyword("channel"),
                        ]));
                    }
                }
                return Ok(forms.join("\n"));
            }
            Err(why) => {
                refused.get_or_insert(why);
            }
        }
    }
    Err(refused.unwrap_or_else(|| NotSent::Undeclared(command.to_string())))
}

/// `given` as a record of the type `members`.
fn record(
    command: &str,
    members: &[(String, Field)],
    given: &Map<String, Json>,
) -> Result<Syntax, NotSent> {
    let held = |name: &str| given.get(name).filter(|value| !value.is_null());
    for name in given.keys().filter(|name| held(name).is_some()) {
        if !members.iter().any(|(known, _)| known == name) {
            return Err(NotSent::Unknown {
                command: command.to_string(),
                member: name.clone(),
                has: members.iter().map(|(name, _)| name.clone()).collect(),
            });
        }
    }
    let mut record = Vec::new();
    for (name, Field { kind, optional }) in members {
        let Some(value) = held(name) else {
            if *optional {
                continue;
            }
            return Err(NotSent::Missing {
                command: command.to_string(),
                member: name.clone(),
                kind: kind.form().to_string(),
            });
        };
        let typed = written(kind, value).filter(|typed| kind.misfit(typed).is_none());
        let typed = typed.ok_or_else(|| NotSent::Unfit {
            command: command.to_string(),
            member: name.clone(),
            kind: kind.form().to_string(),
            value: value.to_string(),
        })?;
        record.push((keyword(name), typed));
    }
    Ok(Syntax::Map(record))
}

/// `value` as the type `kind` has it.
fn written(kind: &Type, value: &Json) -> Option<Syntax> {
    let is_entity = match kind {
        Type::Word(word) => word == "entity",
        Type::Keyword | Type::Enum(_) => true,
        Type::Any => false,
        Type::Record(_) | Type::Keyed { .. } => return None,
    };
    match value {
        Json::String(text) if is_entity => entity(text),
        Json::String(text) => Some(Syntax::Constant(Value::String(text.clone()))),
        Json::Bool(held) => Some(Syntax::Constant(Value::Boolean(*held))),
        Json::Number(number) => {
            let number = match (number.as_u64(), number.as_i64()) {
                (Some(natural), _) => Value::UnsignedInt(natural.into()),
                (None, Some(integer)) => Value::SignedInt(integer.into()),
                (None, None) => Value::Float(number.as_f64()?),
            };
            Some(Syntax::Constant(number))
        }
        Json::Null | Json::Array(_) | Json::Object(_) => None,
    }
}

/// The entity `text` names: `id:ann`, or `:done`, a keyword.
fn entity(text: &str) -> Option<Syntax> {
    if text.starts_with(':') {
        let [form] = &parse(text).ok()?[..] else {
            return None;
        };
        return form.as_label().is_some().then(|| form.clone());
    }
    let entity: Entity = text.parse().ok()?;
    let entity = Syntax::Constant(Value::Entity(entity));
    // One the notation has no spelling for would be read back as another.
    (parse(&entity.to_string()).ok()? == [entity.clone()]).then_some(entity)
}

fn keyword(name: &str) -> Syntax {
    Syntax::Reference(format!(":{name}"))
}

/// The form that asserts the fact `parts`.
fn assert(parts: Vec<Syntax>) -> String {
    let parts = parts.iter().map(Syntax::to_string).collect::<Vec<_>>();
    format!("(assert ({}))", parts.join(" "))
}
