//! The questions the registry asks about a custom element: what its tag
//! names, and what that entity says of itself.

use serde_json::json;
use tonk_schema::query::Query;

/// Every dictionary an element carries, as `(field, domain)`. An entry of
/// one is a fact of its own, `xyz.tonk.element.method/<name>`.
pub const ELEMENT_DICTIONARIES: &[(&str, &str)] = &[
    ("method", "xyz.tonk.element.method"),
    ("attribute", "xyz.tonk.element.attribute"),
    ("getter", "xyz.tonk.element.getter"),
    ("setter", "xyz.tonk.element.setter"),
];

/// One of an element's dictionaries, a row for each entry.
///
/// Each is a question of its own: asked together, an element that declares no
/// getter would answer none of them, and two would come as every pair.
pub fn dictionary(entity: &str, field: &str, domain: &str) -> Result<Query, serde_json::Error> {
    let key = format!("{field}/key");
    serde_json::from_value(json!({
        "terms": {
            "this": entity,
            field: { "?": { "name": field } },
            // Without it an entry comes without its name.
            key.clone(): { "?": { "name": key } },
        },
        "predicate": {
            "with": {
                field: {
                    "the": { "domain": domain, "keyed": "dictionary" },
                    "as": "Text",
                    "cardinality": "one"
                }
            }
        },
    }))
}

/// What the name `name` stands for now, as `entity`.
pub fn name_query(name: &str) -> Query {
    let query = json!({
        "terms": {
            "this": format!("id:{name}"),
            "entity": { "?": { "name": "entity" } },
        },
        "predicate": {
            "with": {
                "entity": { "the": "db.name/referent", "as": "Entity", "cardinality": "one" }
            }
        }
    });
    serde_json::from_value(query).expect("the name query is well-formed")
}
