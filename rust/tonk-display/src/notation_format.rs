//! What a display resolved, as the notation an author would write: an entity
//! as the fact it is, a concept or a command as its declaration.
//!
//! Every screen that shows notation of a display's own making takes it from
//! here: what a page shows for something with no view, the notices, and
//! "inspect this page". Values are printed by dialog's own printer, so what
//! is shown is what a document may hold.
//!
//! The output is a [`Document`], lines tied to the field they are about, and
//! not a text alone: the panel lights a field's line when its place on the
//! page is pointed at and the other way around, and a notice marks the line
//! at fault. `<tonk-notation>` colours text; it can't tell which line is
//! which field.

use std::collections::BTreeMap;

use dialog_corpus::{Value, ValueDataType};
use dialog_notation::Syntax;
use ipld_core::ipld::Ipld;
use serde_json::Value as Json;

use crate::notation_tokens::{Decoration, collect_marks};

/// One line of a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// The line.
    pub text: String,
    /// The field it is about: the key that ties it to its place on the page
    /// and to the same field elsewhere in the panel. `this` is the entity's.
    pub field: Option<String>,
    /// The attribute the field's facts are stored under, where the concept
    /// names one: `io.gozala.prose/content`.
    pub attribute: Option<String>,
}

/// A document, line by line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Document {
    /// The lines, in order.
    pub lines: Vec<Line>,
}

impl Document {
    /// The document as text.
    pub fn text(&self) -> String {
        let lines = self.lines.iter().map(|line| line.text.as_str());
        lines.collect::<Vec<_>>().join("\n")
    }

    /// Each line cut where its colour changes. A text may run over several.
    pub fn spans(&self) -> Vec<Vec<(Decoration, String)>> {
        let text = self.text();
        let mut lines = vec![Vec::new()];
        let mut put = |decoration, run: &str| {
            for (at, part) in run.split('\n').enumerate() {
                if at > 0 {
                    lines.push(Vec::new());
                }
                if let Some(line) = lines.last_mut().filter(|_| !part.is_empty()) {
                    line.push((decoration, part.to_string()));
                }
            }
        };
        let mut end = 0;
        for mark in collect_marks(&text) {
            put(Decoration::Plain, &text[end..mark.from]);
            put(mark.decoration, &text[mark.from..mark.to]);
            end = mark.to;
        }
        put(Decoration::Plain, &text[end..]);
        lines
    }

    fn push(&mut self, field: Option<&str>, attribute: Option<&str>, text: &str) {
        self.lines.extend(text.split('\n').map(|line| Line {
            text: line.to_string(),
            field: field.map(str::to_string),
            attribute: attribute.map(str::to_string),
        }));
    }

    /// The members of a record, one below the other, and what closes the
    /// form after the last.
    fn members(&mut self, open: &str, members: Vec<Member>, close: &str) {
        let last = members.len().saturating_sub(1);
        for (at, member) in members.into_iter().enumerate() {
            let open = if at == 0 { open } else { "   " };
            let close = if at == last { close } else { "" };
            let note = member.note.map(|note| format!(" ; {note}"));
            let text = format!(
                "{open}:{} {}{close}{}",
                member.name,
                member.written,
                note.unwrap_or_default()
            );
            self.push(Some(&member.name), member.attribute.as_deref(), &text);
        }
    }
}

struct Member {
    name: String,
    written: String,
    attribute: Option<String>,
    note: Option<String>,
}

/// What a concept's descriptor says of its fields.
#[derive(Debug, Clone, Default)]
pub struct Fields(BTreeMap<String, Field>);

#[derive(Debug, Clone)]
struct Field {
    /// The attribute its facts are stored under.
    attribute: Option<String>,
    /// The type its value is stored as.
    kind: Option<ValueDataType>,
    /// The type as a concept writes it.
    written: String,
    /// What a concept has no place for: that it holds many, what its
    /// description says.
    note: Option<String>,
}

impl Fields {
    /// The fields `descriptor` declares: none where it is no descriptor.
    pub fn read(descriptor: &str) -> Fields {
        serde_json::from_str(descriptor)
            .map(|descriptor| Fields::of(&descriptor))
            .unwrap_or_default()
    }

    /// The fields `descriptor` declares.
    pub fn of(descriptor: &Json) -> Fields {
        let mut fields = BTreeMap::new();
        for (block, optional) in [("with", false), ("maybe", true)] {
            let block = descriptor.get(block).and_then(Json::as_object);
            for (name, says) in block.into_iter().flatten() {
                fields.insert(name.clone(), Field::of(says, optional));
            }
        }
        Fields(fields)
    }

    /// `value` as the field `name` holds it.
    pub fn spell(&self, name: &str, value: &Ipld) -> String {
        spelled(value, self.0.get(name).and_then(|field| field.kind))
    }

    fn attribute(&self, name: &str) -> Option<String> {
        self.0.get(name)?.attribute.clone()
    }
}

impl Field {
    fn of(says: &Json, optional: bool) -> Field {
        let text = |key: &str| says.get(key).and_then(Json::as_str);
        // A keyed collection names its attribute as a domain and a key.
        let the = says.get("the");
        let domain = the.and_then(|the| the.get("domain"));
        let attribute = domain.or(the).and_then(Json::as_str).map(str::to_string);
        let kind = text("as").and_then(tonk_schema::value_type::stored);
        let written = match (text("as"), kind) {
            (Some(spelling), _) if ValueDataType::named(spelling).is_some() => {
                ValueDataType::named(spelling).map(tonk_schema::value_type::spelled)
            }
            (Some(spelling), _) => Some(spelling.trim_end_matches(':').to_string()),
            (None, _) => None,
        };
        let mut written = written.unwrap_or_else(|| "any".to_string());
        if domain.is_some() {
            written = format!("{{text {written}}}");
        }
        if optional {
            written = format!("(option {written})");
        }
        let many = text("cardinality")
            .or(text("pick"))
            .map(|c| c.trim_end_matches(':'));
        let many = (many == Some("many")).then_some("many");
        let notes: Vec<&str> = many.into_iter().chain(text("description")).collect();
        let note = (!notes.is_empty()).then(|| notes.join(": ").replace('\n', " "));
        Field {
            attribute,
            kind,
            written,
            note,
        }
    }
}

/// The entity `this` as the fact that makes it what it is shown as: the
/// record of `values` under the concept named `concept`.
pub fn fact(
    this: &str,
    concept: Option<&str>,
    values: &BTreeMap<String, Ipld>,
    fields: &Fields,
) -> Document {
    let members = values.iter().filter(|(name, _)| *name != "this");
    let members = members.map(|(name, value)| (name.as_str(), fields.spell(name, value)));
    record(this, concept, members, fields)
}

/// The same, of values written already: `_` for one that isn't there.
pub fn record<'a>(
    this: &str,
    concept: Option<&str>,
    members: impl Iterator<Item = (&'a str, String)>,
    fields: &Fields,
) -> Document {
    let mut document = Document::default();
    let head = format!("({} {}", entity(this), named(concept));
    let members: Vec<Member> = members
        .map(|(name, written)| Member {
            name: name.to_string(),
            written,
            attribute: fields.attribute(name),
            note: None,
        })
        .collect();
    if members.is_empty() {
        document.push(Some("this"), None, &format!("{head} _)"));
        return document;
    }
    document.push(Some("this"), None, &head);
    document.members("  {", members, "})");
    document
}

/// The concept `descriptor` describes, as a document declares it. A command
/// is one like any other.
///
/// It is written from what the display holds, not from the text it was
/// declared by, which says the same.
pub fn declaration(name: Option<&str>, descriptor: &str) -> Document {
    let mut document = Document::default();
    let Ok(says) = serde_json::from_str::<Json>(descriptor) else {
        document.push(None, None, "; the concept could not be read");
        return document;
    };
    let mut head = format!("(concept {}", named(name));
    if let Some(description) = says.get("description").and_then(Json::as_str) {
        let description = Syntax::Constant(Value::String(description.to_string()));
        head = format!("{head} @description {description}");
    }
    if let Some(the) = says.get("the").and_then(Json::as_str) {
        head = format!("{head} :the {the}");
    }
    let members: Vec<Member> = Fields::of(&says)
        .0
        .into_iter()
        .map(|(name, field)| Member {
            name,
            written: field.written,
            attribute: field.attribute,
            note: field.note,
        })
        .collect();
    document.push(None, None, &format!("{head} :as"));
    match members.is_empty() {
        true => document.push(None, None, "  {})"),
        false => document.members("  {", members, "})"),
    }
    document
}

/// The concept `name` that no document declares here.
pub fn missing_concept(name: &str) -> String {
    format!("(concept {} :the _ :as _)", named(Some(name)))
}

/// The view `facet` of the concept `model` that no document declares here.
pub fn missing_view(model: &str, facet: &str) -> String {
    let (model, facet) = (named(Some(model)), named(Some(facet)));
    format!("(view/html (?this {facet} _) (?this {model} _))")
}

/// The concept that gives a view the attribute a page looks for it under, as
/// the view `facet` of `model`, and the short name it declares: `app.todo/item`
/// with `ui` is `:todo-item-view/ui`, kept as `app.todo.item.view/ui`
/// (`Ask::relations` in tonk-document). `None` where `model` is no attribute
/// in full.
pub fn view_concept(model: &str, facet: &str) -> Option<(String, String)> {
    let model = model.trim_start_matches(':');
    let (domain, name) = model.split_once('/')?;
    let (_, last) = domain.rsplit_once('.')?;
    let short = format!(":{last}-{name}-view/{facet}");
    let concept = format!("(concept {short} :the {domain}.{name}.view/{facet} :as {{:html any}})");
    Some((short, concept))
}

/// What to write so that a page finds the view `facet` of `model`: the view's
/// name, and the concept that gives it its attribute where one is needed. A
/// `relation` that is not the model's by the facet's name is a page's own: a
/// page written as one form is found by its name, `:notes/index`.
pub fn view_wanted(model: &str, facet: &str, relation: Option<&str>) -> Option<String> {
    let of_model = view_concept(model, facet);
    let own = relation.filter(|relation| {
        let the = format!(" :the {relation} ");
        !matches!(&of_model, Some((_, concept)) if concept.contains(&the))
    });
    if let Some(name) = own.and_then(|relation| relation.strip_prefix("concept.")) {
        return Some(format!("write a `view/html` of `:{name}`"));
    }
    if own.is_some() {
        return None;
    }
    let (name, concept) = of_model?;
    Some(format!("write a `view/html` of `{name}` after `{concept}`"))
}

/// The name a concept goes by, as a relation: `:todo/card`. One known by its
/// entity alone is written as that, and one with no name as `_`.
fn named(concept: Option<&str>) -> String {
    let Some(name) = concept.filter(|name| !name.is_empty()) else {
        return "_".to_string();
    };
    let bare = name.trim_start_matches(':').trim_end_matches(':');
    match bare.contains(':') {
        true => entity(name),
        false => format!(":{bare}"),
    }
}

/// The entity `name`.
pub fn entity(name: &str) -> String {
    match name.parse() {
        Ok(entity) => Syntax::Constant(Value::Entity(entity)).to_string(),
        Err(_) => name.to_string(),
    }
}

/// `value`, of the type `kind` where that is known, as notation writes it.
pub fn spelled(value: &Ipld, kind: Option<ValueDataType>) -> String {
    syntax(value, kind).to_string()
}

/// `value` as a tree of notation. A string is an entity where its field is
/// typed so; where no type is known, where it reads as one.
fn syntax(value: &Ipld, kind: Option<ValueDataType>) -> Syntax {
    let value = match value {
        Ipld::String(text) => {
            let named = match kind {
                Some(kind) => kind == ValueDataType::Entity,
                None => reads_as_entity(text),
            };
            match text.parse() {
                Ok(entity) if named => Value::Entity(entity),
                _ => Value::String(text.clone()),
            }
        }
        Ipld::Integer(number) => match u128::try_from(*number) {
            Ok(natural) => Value::UnsignedInt(natural),
            Err(_) => Value::SignedInt(*number),
        },
        Ipld::Float(number) => Value::Float(*number),
        Ipld::Bool(held) => Value::Boolean(*held),
        Ipld::Bytes(bytes) => Value::Bytes(bytes.clone()),
        Ipld::List(items) => {
            return Syntax::Tuple(items.iter().map(|item| syntax(item, kind)).collect());
        }
        Ipld::Map(entries) => {
            let entries = entries.iter().map(|(key, entry)| {
                let key = Syntax::Constant(Value::String(key.clone()));
                (key, syntax(entry, kind))
            });
            return Syntax::Map(entries.collect());
        }
        Ipld::Null | Ipld::Link(_) => return Syntax::Blank,
    };
    Syntax::Constant(value)
}

fn reads_as_entity(text: &str) -> bool {
    let parts = text.split_once(':');
    !text.contains(char::is_whitespace)
        && parts.is_some_and(|(scheme, rest)| !scheme.is_empty() && !rest.is_empty())
}

#[cfg(test)]
mod tests {
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    use super::*;

    const CARD: &str = r#"{
        "description": "A \"card\"",
        "with": {
            "title": { "the": "app.card/title", "as": "Text" },
            "by": { "the": "app.card/by", "as": "Entity" },
            "tag": { "the": "app.card/tag", "as": "text:", "cardinality": "many" }
        },
        "maybe": { "size": { "the": "app.card/size", "as": "natural:64" } }
    }"#;

    fn values(pairs: &[(&str, Ipld)]) -> BTreeMap<String, Ipld> {
        let pairs = pairs.iter();
        pairs
            .map(|(name, value)| (name.to_string(), value.clone()))
            .collect()
    }

    fn text(text: &str) -> Ipld {
        Ipld::String(text.into())
    }

    #[dialog_common::test]
    fn it_writes_an_entity_as_a_fact_dialog_reads() {
        let values = values(&[
            ("this", text("did:key:zMk")),
            ("title", text("id:not-one, \"but\"\na \\ text")),
            ("by", text("id:ann")),
            ("size", Ipld::Integer(3)),
            ("tag", Ipld::List(vec![text("a"), text("b")])),
        ]);
        let document = fact(
            "did:key:zMk",
            Some("todo/card"),
            &values,
            &Fields::read(CARD),
        );
        assert_eq!(
            document.text(),
            "(did:key:zMk :todo/card\n  {:by id:ann\n   :size 3\n   :tag [\"a\" \"b\"]\n   \
             :title \"id:not-one, \\\"but\\\"\na \\\\ text\"})"
        );
        assert_eq!(dialog_notation::parse(&document.text()).unwrap().len(), 1);
    }

    #[dialog_common::test]
    fn it_ties_every_line_to_its_field_and_attribute() {
        let values = values(&[("title", text("a\nb")), ("by", text("id:ann"))]);
        let document = fact("id:x", Some("card"), &values, &Fields::read(CARD));
        let lines = document.lines.iter();
        let lines: Vec<_> = lines
            .map(|line| (line.field.as_deref(), line.attribute.as_deref()))
            .collect();
        assert_eq!(
            lines,
            [
                (Some("this"), None),
                (Some("by"), Some("app.card/by")),
                (Some("title"), Some("app.card/title")),
                (Some("title"), Some("app.card/title")),
            ]
        );
    }

    #[dialog_common::test]
    fn it_colours_the_lines_it_has() {
        let values = values(&[("title", text("a\nb"))]);
        let document = fact("id:x", Some("card"), &values, &Fields::read(CARD));
        let spans = document.spans();
        let lines: Vec<String> = spans
            .iter()
            .map(|line| line.iter().map(|(_, text)| text.as_str()).collect())
            .collect();
        assert_eq!(lines.join("\n"), document.text());
        assert_eq!(spans[2][0], (Decoration::String, "b\"".to_string()));
        assert!(spans[1].contains(&(Decoration::Key, ":title".to_string())));
    }

    #[dialog_common::test]
    fn it_declares_a_concept() {
        let document = declaration(Some("todo/card"), CARD);
        assert_eq!(
            document.text(),
            "(concept :todo/card @description \"A \\\"card\\\"\" :as\n  {:by entity\n   \
             :size (option natural:64)\n   :tag text ; many\n   :title text})"
        );
        assert_eq!(dialog_notation::parse(&document.text()).unwrap().len(), 1);
        assert_eq!(document.lines[3].attribute.as_deref(), Some("app.card/tag"));
    }

    #[dialog_common::test]
    fn it_writes_what_has_no_name_or_no_values() {
        let none = BTreeMap::new();
        let fact = |concept| fact("done:", concept, &none, &Fields::default()).text();
        assert_eq!(fact(None), "(:done _ _)");
        assert_eq!(fact(Some("tonk:view/x")), "(:done tonk:view/x _)");
        assert_eq!(
            declaration(None, "no").text(),
            "; the concept could not be read"
        );
    }

    #[dialog_common::test]
    fn it_names_what_is_missing_in_forms_that_read() {
        let concept = missing_concept("todo/card");
        assert_eq!(concept, "(concept :todo/card :the _ :as _)");
        let view = missing_view("todo/card", "todo/row");
        assert_eq!(view, "(view/html (?this :todo/row _) (?this :todo/card _))");
        let forms = dialog_notation::parse(&format!("{concept}\n{view}"));
        assert_eq!(forms.unwrap().len(), 2);
    }

    #[dialog_common::test]
    fn it_says_the_concept_a_page_finds_a_view_by() {
        let concept = view_concept(":app.todo/item", "ui");
        let line = "(concept :todo-item-view/ui :the app.todo.item.view/ui :as {:html any})";
        let short = ":todo-item-view/ui".to_owned();
        assert_eq!(concept, Some((short, line.to_owned())));
        assert_eq!(dialog_notation::parse(line).unwrap().len(), 1);
        for short in ["todo/item", "item", ""] {
            assert_eq!(view_concept(short, "ui"), None, "{short} is no attribute");
        }
    }

    #[dialog_common::test]
    fn it_names_a_page_by_itself_where_that_is_its_view() {
        let of_model = view_wanted("app.todo/item", "ui", None);
        assert!(
            of_model
                .as_ref()
                .is_some_and(|to| to.contains(":todo-item-view/ui"))
        );
        let named = view_wanted("app.todo/item", "ui", Some("app.todo.item.view/ui"));
        assert_eq!(named, of_model);
        let page = view_wanted("concept.notes/index", "ui", Some("concept.notes/index"));
        assert_eq!(
            page.as_deref(),
            Some("write a `view/html` of `:notes/index`")
        );
        assert_eq!(view_wanted("app/hub", "ui", Some("app.hub/page")), None);
    }
}
