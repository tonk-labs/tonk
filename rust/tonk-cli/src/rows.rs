//! The rows a question of a [`Shape`] answered, put together by entity: its
//! record, and each value of a field that has many.

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow};
use dialog_corpus::Value;
use dialog_notation::{Syntax, parse};
use serde_json::{Map, Value as Json};
use tonk_worker_api::Match;

use crate::output::Format;
use crate::shape::Shape;

/// One entity a question found.
#[derive(Clone, Debug, PartialEq)]
pub struct Instance {
    /// The entity.
    pub this: String,
    /// Its fields. One that has many values is a list.
    pub fields: Map<String, Json>,
    /// Its rows, as notation.
    pub rows: Vec<String>,
}

/// What [`Shape::query`] of `shape` answered.
///
/// The first block says which entities there are. The others add to those,
/// each the values of one field.
pub fn instances(shape: &Shape, blocks: &[Match]) -> Result<Vec<Instance>> {
    if let Some(error) = blocks.iter().find_map(|block| block.error.as_ref()) {
        return Err(anyhow!("{error}"));
    }
    let Some((found, many)) = blocks.split_first() else {
        return Ok(Vec::new());
    };
    let mut instances: Vec<Instance> = Vec::new();
    let mut places = BTreeMap::new();
    let listed = shape.fields.iter().filter(|field| field.many);
    let listed: Vec<&str> = listed.map(|field| &*field.name).collect();
    for row in &found.results {
        let (this, said, fact) = read(&row.text)?;
        let at = *places.entry(this.clone()).or_insert_with(|| {
            let fields = listed
                .iter()
                .map(|name| (name.to_string(), Json::Array(vec![])));
            instances.push(Instance {
                this,
                fields: fields.collect(),
                rows: Vec::new(),
            });
            instances.len() - 1
        });
        let instance = &mut instances[at];
        instance.rows.push(fact);
        match json(&said) {
            Json::Object(fields) => instance.fields.extend(fields),
            value => {
                instance.fields.insert("value".into(), value);
            }
        }
    }
    for (name, block) in listed.iter().zip(many) {
        for row in &block.results {
            let (this, said, fact) = read(&row.text)?;
            // Written between the two reads, where it is of none found.
            let Some(at) = places.get(&this) else {
                continue;
            };
            let instance = &mut instances[*at];
            instance.rows.push(fact);
            if let Some(Json::Array(values)) = instance.fields.get_mut(*name) {
                values.push(json(&said));
            }
        }
    }
    Ok(instances)
}

/// `instances` as notation with their number, or as a JSON array that holds
/// `this` beside the fields of each.
pub fn render_instances(instances: &[Instance], format: Format, name: &str) -> Result<String> {
    if format == Format::Notation {
        let rows = instances.iter().flat_map(|instance| &instance.rows);
        let mut out: String = rows.map(|row| format!("{}\n", row.trim_end())).collect();
        let plural = if instances.len() == 1 { "" } else { "s" };
        out += &format!("; {} {name} instance{plural}\n", instances.len());
        return Ok(out);
    }
    let objects: Vec<Json> = instances
        .iter()
        .map(|instance| {
            let this = || Json::String(instance.this.clone());
            let mut object = Map::new();
            object.insert("this".into(), this());
            object.extend(instance.fields.clone());
            // Again, so that a field of that name does not hide the entity.
            object.insert("this".into(), this());
            Json::Object(object)
        })
        .collect();
    let mut text = serde_json::to_string_pretty(&objects).context("the rows aren't JSON")?;
    text.push('\n');
    Ok(text)
}

/// The entity a row is of, what it says of it, and the fact it is:
/// `(todo:1 :todo/title "Milk")`, or the same parts in a list, as a question
/// with conditions answers.
fn read(row: &str) -> Result<(String, Syntax, String)> {
    let odd = || anyhow!("the branch answered a row this release doesn't read: {row}");
    let forms = parse(row).map_err(|_| odd())?;
    let (of, said) = match &forms[..] {
        [Syntax::Application(of, said)] => (&**of, said.items.last()),
        [Syntax::Tuple(parts)] => (parts.first().ok_or_else(odd)?, parts.last()),
        _ => return Err(odd()),
    };
    let (Syntax::Constant(Value::Entity(of)), Some(said)) = (of, said) else {
        return Err(odd());
    };
    let row = row.trim();
    let parts = row.strip_prefix('[').and_then(|row| row.strip_suffix(']'));
    let fact = parts.map_or_else(|| row.to_owned(), |parts| format!("({parts})"));
    Ok((of.to_string(), said.clone(), fact))
}

/// A value of the notation as JSON has it. What JSON has no kind for is the
/// text the notation writes it as.
fn json(value: &Syntax) -> Json {
    match value {
        Syntax::Constant(Value::String(text)) => Json::String(text.clone()),
        Syntax::Constant(Value::Boolean(value)) => Json::Bool(*value),
        Syntax::Constant(Value::Entity(entity)) => {
            let entity = entity.as_str();
            Json::String(match entity.strip_suffix(':') {
                Some(word) => format!(":{word}"),
                None => entity.into(),
            })
        }
        Syntax::Constant(Value::UnsignedInt(_) | Value::SignedInt(_) | Value::Float(_)) => {
            let text = value.to_string();
            // As JSON's own number, where that holds it whole.
            let number = serde_json::from_str::<serde_json::Number>(&text).ok();
            let whole = number.filter(|number| {
                number.is_i64() || number.is_u64() || text.contains(['.', 'e', 'E'])
            });
            whole.map_or(Json::String(text), Json::Number)
        }
        Syntax::Map(entries) => entries
            .iter()
            .map(|(key, value)| (member(key), json(value)))
            .collect(),
        Syntax::Tuple(items) => items.iter().map(json).collect(),
        other => Json::String(other.to_string()),
    }
}

/// The name of a member: `title`, of `:title` and of `"title"`.
fn member(key: &Syntax) -> String {
    match json(key) {
        Json::String(name) => name.strip_prefix(':').unwrap_or(&name).into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests;
