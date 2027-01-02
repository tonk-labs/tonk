//! The words dialog has itself: its forms, its types, and what it computes.

use dialog_query::formula::arguments::{Arguments, arguments};
use dialog_query::formula::name::short_of;
use dialog_query::{FormulaQuery, ResolverQuery, Schema};

/// A form, and how one is written.
pub(crate) struct Form {
    pub name: &'static str,
    pub detail: &'static str,
    pub example: &'static str,
    /// Whether it stands on its own in a document, and in another form.
    pub alone: bool,
    pub inside: bool,
}

const fn form(
    name: &'static str,
    (alone, inside): (bool, bool),
    detail: &'static str,
    example: &'static str,
) -> Form {
    Form {
        name,
        detail,
        example,
        alone,
        inside,
    }
}

const ALONE: (bool, bool) = (true, false);
const INSIDE: (bool, bool) = (false, true);
const EITHER: (bool, bool) = (true, true);

/// The forms a person writes.
pub(crate) const FORMS: &[Form] = &[
    form(
        "concept",
        ALONE,
        "Declares a relation: its name, the attribute its facts are kept under and the type of its value.",
        "(concept :todo/title :the app.todo/title :as text)",
    ),
    form(
        "rule",
        ALONE,
        "While its conditions are met, deduces a fact, or writes.",
        "(rule (deduce (?t :todo/open true)) (?t :todo/done false))",
    ),
    form(
        "view/html",
        ALONE,
        "A rule whose fact holds markup.",
        "(view/html (?t :todo/view [:li ?title]) (?t :todo/title ?title))",
    ),
    form(
        "query",
        ALONE,
        "Answers what a rule would deduce, and keeps nothing. A fact by itself asks too, `(?t :todo/title ?title)`.",
        "(query (deduce (?t :my/open ?title)) (?t :todo/title ?title) (?t :todo/done false))",
    ),
    form(
        "assert",
        EITHER,
        "Writes a fact.",
        "(assert (todo:1 :todo/title \"Buy milk\"))",
    ),
    form(
        "retract",
        EITHER,
        "Takes a fact back. `_` for its value takes back whatever is there.",
        "(retract (todo:1 :todo/title _))",
    ),
    form(
        "uninstall",
        ALONE,
        "Takes a rule back.",
        "(uninstall deduce:1:7U3mRX3PAhhhxHHcT4g5QGiQgGW5CCAs27U9shic7BNv)",
    ),
    form(
        "deduce",
        INSIDE,
        "The fact holds while the rule's conditions are met, and is not stored.",
        "(rule (deduce (?t :todo/open true)) (?t :todo/done false))",
    ),
    form(
        "unless",
        INSIDE,
        "Met where nothing matches the condition in it.",
        "(query (deduce (?t :my/open ?title)) (?t :todo/title ?title) (unless (?t :todo/done true)))",
    ),
    form(
        "option",
        INSIDE,
        "A value that may be missing. In a type, one a subject may have none of.",
        "(?t :todo/title ?title :todo/done (option ?done))",
    ),
    form(
        "distinct",
        INSIDE,
        "Every value there is, each once.",
        "(query (deduce (my:list :my/titles (distinct ?title))) (?t :todo/title ?title))",
    ),
    form(
        "count",
        INSIDE,
        "How many distinct values there are.",
        "(query (deduce (my:list :my/todos (count ?t))) (?t :todo/title _))",
    ),
    form(
        "max",
        INSIDE,
        "The greatest value.",
        "(todo:1 :todo/title* (max ?title))",
    ),
    form(
        "min",
        INSIDE,
        "The least value.",
        "(todo:1 :todo/title* (min ?title))",
    ),
];

/// The conditions on two values, each written between them.
pub(crate) const CONSTRAINTS: &[(&str, &str, &str)] = &[
    ("=", "Both are the same value.", "(?x = ?y)"),
    ("<", "The first is less than the second.", "(?x < ?y)"),
    (
        "<=",
        "The first is not greater than the second.",
        "(?x <= ?y)",
    ),
    (">", "The first is greater than the second.", "(?x > ?y)"),
    (">=", "The first is not less than the second.", "(?x >= ?y)"),
    (
        "coalesce",
        "`:value` where it has one, and `:default` where it has none.",
        "({:value ?x :default false} coalesce ?y)",
    ),
];

/// A cell a formula reads or gives.
#[derive(Clone, Debug)]
pub(crate) struct Cell {
    pub name: String,
    pub description: String,
}

/// Something dialog computes or reads for a rule: `math-sum`, `tree-node`.
#[derive(Clone, Debug)]
pub(crate) struct Formula {
    pub name: String,
    /// `formula`, or `resolver` for one that reads the tree a store keeps.
    pub kind: &'static str,
    /// What it reads, in the order it is written.
    pub inputs: Vec<Cell>,
    /// Whether it takes them as a list, `[?a ?b]`, and not by name.
    pub listed: bool,
    /// What it gives. One called `is` is the value itself.
    pub outputs: Vec<Cell>,
}

impl Formula {
    fn new(engine: &str, kind: &'static str, schema: &Schema) -> Self {
        let mut cells: Vec<_> = schema.iter().collect();
        cells.sort_by_key(|(name, _)| *name);
        let (inputs, outputs): (Vec<_>, Vec<_>) = cells
            .into_iter()
            .partition(|(_, field)| field.requirement().is_required());
        let cell = |(name, field): (&String, &dialog_query::Field)| Cell {
            name: name.clone(),
            description: field.description().to_string(),
        };
        let mut inputs: Vec<Cell> = inputs.into_iter().map(cell).collect();
        let written = arguments(engine);
        if let Some(written) = &written {
            let places = written.cells();
            inputs.sort_by_key(|cell| places.iter().position(|place| *place == cell.name));
            for cell in &mut inputs {
                if let Some(name) = written.name(&cell.name) {
                    cell.name = name.into();
                }
            }
        }
        Formula {
            name: short_of(engine),
            kind,
            inputs,
            listed: matches!(written, Some(Arguments::Listed(_))),
            outputs: outputs.into_iter().map(cell).collect(),
        }
    }

    /// How it is written: `([?of ?with] math-sum ?is)`.
    pub fn usage(&self) -> String {
        let record = |cells: &[Cell]| match cells {
            [one] if one.name == "is" || one.name == "of" => format!("?{}", one.name),
            cells => {
                let cells = cells.iter().map(|cell| format!(":{0} ?{0}", cell.name));
                format!("{{{}}}", cells.collect::<Vec<_>>().join(" "))
            }
        };
        let input = match self.inputs.as_slice() {
            // What the entity is made from, under names of the rule's own.
            _ if self.name == "entity-from" => "{:of ?of}".into(),
            [one] => format!("?{}", one.name),
            [first, second] if self.listed => format!("[?{} ?{}]", first.name, second.name),
            inputs => record(inputs),
        };
        format!("({input} {} {})", self.name, record(&self.outputs))
    }
}

/// Those of the engine the notation gives no name.
const UNNAMED: [&str; 12] = [
    "attribute-parts",
    "decimal-sum",
    "decimal-difference",
    "decimal-product",
    "decimal-quotient",
    "entity-derive",
    "position-parts",
    "revision",
    "revision-parent",
    "revision-slot",
    "signed-integer-parse",
    "unsigned-integer-parse",
];

/// Every formula and resolver a rule may name.
pub(crate) fn formulas() -> Vec<Formula> {
    let formulas = FormulaQuery::registered();
    let mut all: Vec<Formula> = formulas
        .iter()
        .map(|(name, schema)| Formula::new(name, "formula", schema))
        .filter(|formula| !UNNAMED.contains(&&*formula.name))
        .collect();
    let resolvers = dialog_notation::phase::primitive::RESOLVERS;
    all.extend(resolvers.into_iter().filter_map(|name| {
        let engine = dialog_query::formula::name::engine(name)
            .map(ToString::to_string)
            .unwrap_or_else(|| name.replacen('-', "/", 1));
        let blank = serde_json::json!({ "assert": engine, "where": {} });
        let query: ResolverQuery = serde_json::from_value(blank).ok()?;
        Some(Formula::new(&engine, "resolver", &query.schema()))
    }));
    all
}

/// The words a concept's type is written with, and what each takes.
pub(crate) const TYPES: &[(&str, &str)] = &[
    ("any", "A value of any type."),
    ("boolean", "`true` or `false`."),
    ("bytes", "Bytes, such as a file's."),
    ("entity", "What facts are of, such as `todo:1`."),
    ("float", "A number with a fraction, such as `1.5`."),
    ("integer", "A whole number, such as `-3`."),
    ("keyword", "A name, such as `:done`."),
    ("natural", "A whole number from 0 up."),
    ("symbol", "An attribute's name, such as `app.todo/title`."),
    ("text", "A text, such as `\"Milk\"`."),
];
