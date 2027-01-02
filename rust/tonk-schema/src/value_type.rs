//! The types of values, as a descriptor spells them.
//!
//! The types are dialog's own ([`ValueDataType`]). What is here reads the
//! spellings a descriptor may hold and names a type to a person.

use dialog_corpus::ValueDataType;

/// The kind of value a type stores, from its entity (`text:`), the entity
/// without its colon (`text`), or the name an earlier release wrote
/// (`Text`). A sized number type stores its kind's numbers, and `number:`
/// reads as a float, every JavaScript number being one.
pub fn stored(spelling: &str) -> Option<ValueDataType> {
    let named =
        ValueDataType::named(spelling).or_else(|| ValueDataType::named(&format!("{spelling}:")))?;
    Some(match named.storage() {
        ValueDataType::Number => ValueDataType::Float,
        stored => stored,
    })
}

/// How a type is written: its entity without a trailing colon, `text`.
pub fn spelled(kind: ValueDataType) -> String {
    let uri = kind.uri();
    uri.strip_suffix(':').unwrap_or(&uri).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[dialog_common::test]
    fn it_reads_every_spelling_of_a_type() {
        for spelling in ["text:", "text", "Text"] {
            assert_eq!(stored(spelling), Some(ValueDataType::String));
        }
        assert_eq!(stored("natural:64"), Some(ValueDataType::UnsignedInt));
        assert_eq!(stored("UnsignedInteger"), Some(ValueDataType::UnsignedInt));
        assert_eq!(stored("float:32"), Some(ValueDataType::Float));
        assert_eq!(stored("number"), Some(ValueDataType::Float));
        assert_eq!(stored("natural:7"), None);
        assert_eq!(stored("person"), None);
    }

    #[dialog_common::test]
    fn it_spells_a_type_without_its_colon() {
        assert_eq!(spelled(ValueDataType::String), "text");
        assert_eq!(spelled(ValueDataType::U64), "natural:64");
    }
}
