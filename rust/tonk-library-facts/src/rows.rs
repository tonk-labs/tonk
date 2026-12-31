//! What a document says, as bytes: each fact with its value as a branch
//! stores it.

use dialog_corpus::{Entity, Fact, Relation, Value, ValueDataType};
use dialog_query::concept::descriptor::ConceptStatement;
use serde::{Deserialize, Serialize};
use tonk_document::Says;

#[derive(Serialize, Deserialize)]
struct Rows {
    facts: Vec<Row>,
    commands: Vec<ConceptStatement>,
}

#[derive(Serialize, Deserialize)]
struct Row(Relation, Entity, u8, #[serde(with = "serde_bytes")] Vec<u8>);

#[allow(dead_code)]
pub fn write(says: &Says) -> Vec<u8> {
    let facts = says.facts.iter().map(|fact| {
        let kind = fact.is.data_type().into();
        let value = fact.is.to_bytes();
        Row(fact.the.clone(), fact.of.clone(), kind, value.to_vec())
    });
    let rows = Rows {
        facts: facts.collect(),
        commands: says.commands.clone(),
    };
    serde_ipld_dagcbor::to_vec(&rows).expect("facts are written")
}

#[allow(dead_code)]
pub fn read(bytes: &[u8]) -> Result<Says, String> {
    let rows: Rows = serde_ipld_dagcbor::from_slice(bytes).map_err(|error| error.to_string())?;
    let facts = rows.facts.into_iter().map(|Row(the, of, kind, value)| {
        let is = Value::try_from((ValueDataType::from(kind), value));
        let is = is.map_err(|error| error.to_string())?;
        Ok(Fact { the, of, is })
    });
    Ok(Says {
        facts: facts.collect::<Result<_, String>>()?,
        commands: rows.commands,
    })
}
