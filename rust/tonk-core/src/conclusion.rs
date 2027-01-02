//! On-the-wire shape for query results — a serializable projection of
//! [`ConceptConclusion`] that workers emit and browser clients
//! deserialize.
//!
//! [`Conclusion`] and [`Frame`] are engine-free data types and live in
//! `tonk-worker-api` so the page can name them without linking the
//! datalog engine; they are re-exported here at their historical
//! `tonk_core::conclusion::*` paths. Only [`project`] — which reads a
//! raw engine [`ConceptConclusion`] — needs the engine, so it stays
//! here as a free function.

use std::collections::BTreeMap;

use dialog_corpus::{Composite, CompositeKind, Value};
use dialog_query::{Any, ConceptConclusion, Parameters, Term};
use ipld_core::ipld::Ipld;
use ipld_core::serde::to_ipld;

pub use tonk_worker_api::{Conclusion, Frame};

/// Project a [`ConceptConclusion`] using the query's `terms` to
/// discover which field names were bound.
///
/// Variable terms read their value from the match's bindings; constant
/// terms emit the constant directly. Constants matter for filter
/// use-cases — `terms.name = "Alice"` means the caller already knows
/// the value and the engine won't bind a variable for it; without
/// surfacing the constant here, `fields["name"]` would be missing for
/// every row even though every row's `name` is, by construction,
/// `"Alice"`.
pub fn project(conclusion: &ConceptConclusion, terms: &Parameters) -> Conclusion {
    let mut fields = BTreeMap::new();
    for (name, term) in terms.iter() {
        let value = match term {
            Term::Constant(value) => value_to_ipld(value),
            // `lookup` yields a `Binding`: a `Present` value, or
            // `Absent` for an optional field this entity lacks.
            // Absent fields are simply omitted from the wire
            // projection.
            Term::Variable { .. } => conclusion
                .source()
                .lookup(&Term::<Any>::var(name.clone()))
                .ok()
                .and_then(|binding| binding.as_value().and_then(value_to_ipld)),
        };
        if let Some(value) = value {
            fields.insert(name.clone(), value);
        }
    }
    // A keyed-collection entry arrives as two terms, the field and its
    // key operand (`block`, `block/key`). On the wire the field holds
    // the entry as a one-key map, `{key: value}`, so the fold across
    // rows merges entries by key and a sequence's map comes out in
    // position order.
    let keys: Vec<String> = fields
        .keys()
        .filter(|name| name.ends_with("/key"))
        .cloned()
        .collect();
    for key_operand in keys {
        let field = key_operand.trim_end_matches("/key").to_owned();
        let Some(Ipld::String(key)) = fields.remove(&key_operand) else {
            continue;
        };
        if let Some(value) = fields.remove(&field) {
            fields.insert(field, Ipld::Map(BTreeMap::from([(key, value)])));
        }
    }
    Conclusion {
        this: conclusion.entity().to_string(),
        fields,
    }
}

/// Convert a [`Value`] into [`Ipld`] for the wire projection.
///
/// `ipld_core`'s serde serializer rejects `u128` outright, so the
/// derived [`Value`] serialization drops every
/// [`Value::UnsignedInt`] field on the floor (it serializes as
/// `serialize_u128`, which errors). Map unsigned integers that fit
/// in `i128` to [`Ipld::Integer`] directly; values past `i128::MAX`
/// fall back to a decimal string so they survive the hop rather
/// than vanishing. Every other variant goes over bare
/// ([`Value::untagged`]): the IPLD serializer is a binary one, under
/// which dialog tags every value by its type (`{"text:": "foo"}`),
/// and the UI reads a field as the plain string, number or boolean
/// it displays. A composite goes over as the list or the map it is, so
/// a page reads its parts.
fn value_to_ipld(value: &Value) -> Option<Ipld> {
    match value {
        Value::UnsignedInt(u) => Some(match i128::try_from(*u) {
            Ok(i) => Ipld::Integer(i),
            Err(_) => Ipld::String(u.to_string()),
        }),
        Value::Composite(parts) => {
            composite_to_ipld(parts).or_else(|| to_ipld(value.untagged()).ok())
        }
        other => to_ipld(other.untagged()).ok(),
    }
}

/// The list or the map `parts` is. None for a map with a key that is
/// neither text nor a whole number, which a map on the wire can't hold.
fn composite_to_ipld(parts: &Composite) -> Option<Ipld> {
    if parts.kind() != CompositeKind::Map {
        let items = parts.items().map(|item| value_to_ipld(&item));
        return items.collect::<Option<_>>().map(Ipld::List);
    }
    let entries = parts.entries().map(|(key, value)| {
        let key = match value_to_ipld(&key)? {
            Ipld::String(key) => key,
            Ipld::Integer(key) => key.to_string(),
            _ => return None,
        };
        Some((key, value_to_ipld(&value)?))
    });
    entries.collect::<Option<_>>().map(Ipld::Map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "wasm32")]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test_configure!(run_in_browser);

    /// An unsigned-integer field (the column `width`) must survive
    /// projection. `ipld_core`'s serde path errors on `u128`, so
    /// the derived `Value` serialization silently drops it — which
    /// is why a seeded `width` never reached the board renderer.
    #[dialog_common::test]
    fn it_projects_an_unsigned_integer_value() {
        assert_eq!(
            value_to_ipld(&Value::UnsignedInt(40)),
            Some(Ipld::Integer(40)),
        );
    }

    /// A signed integer round-trips through the derived path
    /// unchanged — the regression was unsigned-only.
    #[dialog_common::test]
    fn it_projects_a_signed_integer_value() {
        assert_eq!(
            value_to_ipld(&Value::SignedInt(-7)),
            Some(Ipld::Integer(-7)),
        );
    }

    /// A list field reaches the page as a list, and a map as a map: a
    /// page can't read the bytes they are stored in.
    #[dialog_common::test]
    fn it_projects_a_list_and_a_map_by_their_parts() {
        let at = Value::Entity("notes:".parse().unwrap());
        let count = (Value::String("count".into()), Value::UnsignedInt(2));
        let map = Value::Composite(Composite::map([count]).unwrap());
        let list = Value::Composite(Composite::list([at, map]).unwrap());
        assert_eq!(
            value_to_ipld(&list),
            Some(Ipld::List(vec![
                Ipld::String("notes:".into()),
                Ipld::Map(BTreeMap::from([("count".into(), Ipld::Integer(2))])),
            ])),
        );
    }
}
