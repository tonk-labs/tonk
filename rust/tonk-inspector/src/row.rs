//! What a row of a result says. A row comes as notation, a fact written out,
//! and is read here by dialog's own reader, so an entity, a text and a number
//! stay apart in every view of it.

use dialog_notation::{Syntax, parse};

/// A row, taken apart.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row {
    /// What it is a fact of, as notation. A command has no subject.
    pub this: Option<String>,
    /// Its relation, by the name notation gives it: `todo/title`.
    pub relation: String,
    /// The members of the record it holds, or where the value is no record,
    /// the value under the relation's own name.
    pub fields: Vec<(String, Syntax)>,
    /// Whether it holds a record: a concept with members, which a view may
    /// draw.
    pub record: bool,
}

impl Row {
    /// What `text` says; `None` where it is no fact, such as a definition.
    pub fn read(text: &str) -> Option<Row> {
        let forms = parse(text).ok()?;
        let [Syntax::Application(head, said)] = &forms[..] else {
            return None;
        };
        if let Some(command) = head.as_label() {
            // A record alone is read as the call's own named parts, but for
            // `:of`, which is read as the one part with no name.
            let (alone, record) = match said.terms.is_empty() {
                true => (command, false),
                false => ("of", true),
            };
            let alone = said
                .items
                .iter()
                .map(|value| (alone.to_string(), value.clone()));
            let parts = said.terms.iter();
            let parts = parts.map(|(name, value)| (name.clone(), value.clone()));
            return Some(Row {
                this: None,
                relation: command.to_string(),
                fields: alone.chain(parts).collect(),
                record,
            });
        }
        // Relations and values by turns, and after them where it is kept.
        let mut pairs = Vec::new();
        for pair in said.items.chunks(2) {
            let [relation, value] = pair else {
                return None;
            };
            pairs.push((relation.as_label()?, value));
        }
        pairs.retain(|(relation, _)| *relation != "in");
        let named = matches!(**head, Syntax::Constant(_));
        (named && !pairs.is_empty()).then(|| Row::of(head.to_string(), pairs))
    }

    fn of(this: String, pairs: Vec<(&str, &Syntax)>) -> Row {
        let this = Some(this);
        let relation = pairs[0].0.to_string();
        if let [(_, Syntax::Map(members))] = &pairs[..] {
            let members = members.iter();
            return Row {
                this,
                relation,
                record: true,
                fields: members
                    .map(|(key, value)| (name(key), value.clone()))
                    .collect(),
            };
        }
        let fields = pairs.into_iter();
        Row {
            this,
            relation,
            record: false,
            fields: fields
                .map(|(name, value)| (name.into(), value.clone()))
                .collect(),
        }
    }

    /// The text of the member `name`.
    pub fn text(&self, name: &str) -> Option<&str> {
        let (_, value) = self.fields.iter().find(|(member, _)| member == name)?;
        text(value)
    }
}

/// The key of a member, with no colon: `title`, or `"N1"` of a collection.
pub(crate) fn name(key: &Syntax) -> String {
    let key = key.to_string();
    key.strip_prefix(':').map_or(key.clone(), Into::into)
}

/// The characters of `value`, where it is a text.
pub(crate) fn text(value: &Syntax) -> Option<&str> {
    match value {
        Syntax::Constant(dialog_query::Value::String(text)) => Some(text),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    use super::*;

    fn fields(row: &Row) -> Vec<(&str, String)> {
        let fields = row.fields.iter();
        fields
            .map(|(name, value)| (&**name, value.to_string()))
            .collect()
    }

    #[dialog_common::test]
    fn it_reads_the_members_of_a_record() {
        let row = Row::read(r#"(todo:1 :todo/card {:title "a:b" :by id:ann :size 3})"#).unwrap();
        assert_eq!(row.this.as_deref(), Some("todo:1"));
        assert_eq!(row.relation, "todo/card");
        assert!(row.record);
        assert_eq!(row.text("title"), Some("a:b"));
        assert_eq!(row.text("by"), None, "an entity is no text");
        let mut fields = fields(&row);
        fields.sort();
        assert_eq!(
            fields,
            [
                ("by", "id:ann".into()),
                ("size", "3".into()),
                ("title", "\"a:b\"".into())
            ]
        );
    }

    #[dialog_common::test]
    fn it_reads_facts_by_their_relations() {
        let row = Row::read(r#"(todo:1 :todo/title "Milk" :todo/done false :in :session)"#);
        let row = row.unwrap();
        assert!(!row.record);
        assert_eq!(
            fields(&row),
            [
                ("todo/title", "\"Milk\"".into()),
                ("todo/done", "false".into())
            ]
        );
        let entry = Row::read(r#"(id:nb :notebook/at* {"N1" id:a})"#).unwrap();
        assert_eq!(fields(&entry), [("\"N1\"", "id:a".into())]);
    }

    #[dialog_common::test]
    fn it_reads_a_command_which_has_no_subject() {
        let row = Row::read(r#"(:todo/add! {:title "Milk"})"#).unwrap();
        assert_eq!((&row.this, &*row.relation), (&None, "todo/add!"));
        assert_eq!(row.text("title"), Some("Milk"));
        let row = Row::read(r#"(:todo/note! {:of todo:1 :text "Milk"})"#).unwrap();
        assert_eq!(
            fields(&row),
            [("of", "todo:1".into()), ("text", "\"Milk\"".into())]
        );
    }

    #[dialog_common::test]
    fn it_reads_no_fact_in_a_definition() {
        for text in [
            "(concept :todo/title :the app.todo/title :as text)",
            "(rule (deduce (?t :a/b true)) (?t :a/c true))",
            "(todo:1 :todo/title",
            "",
        ] {
            assert_eq!(Row::read(text), None, "{text}");
        }
    }
}
