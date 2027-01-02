//! What the authoring verbs (`tonk concept add`, `tonk view add`,
//! `tonk element add`, `tonk space home`) check before anything is written:
//! flags, tags, and the names of methods. No I/O. What they write is
//! [`crate::shape`]'s.

use std::fmt::Write as _;

use crate::shape::{NewField, Texts};

/// One of the four standard `show` facets `tonk view add` authors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewKind {
    /// The detail presentation (`show: {ui: …}`).
    Detail,
    /// The entity-set presentation (`show: {directory: …}`).
    Directory,
    /// A compact reference label (`show: {label: …}`).
    Label,
    /// A browser-tab title (`show: {title: …}`).
    Title,
}

impl ViewKind {
    /// The `show` entry key this kind writes.
    pub fn facet(self) -> &'static str {
        match self {
            Self::Detail => "ui",
            Self::Directory => "directory",
            Self::Label => "label",
            Self::Title => "title",
        }
    }

    /// Whether a first view of this kind can sensibly surface a model's
    /// directory on an otherwise blank home.
    pub fn can_auto_surface(self) -> bool {
        matches!(self, Self::Detail | Self::Directory)
    }
}

/// Error parsing a raw `--field` flag or building notation from it.
#[derive(Debug, thiserror::Error)]
pub enum AuthoringError {
    /// The raw value didn't split into exactly three `:`-separated
    /// parts (`<field>:<type>:<cardinality>`).
    #[error(
        "--field '{raw}' is malformed; expected <field>:<type>:<cardinality>, e.g. title:text:one"
    )]
    BadAttrSpec {
        /// The raw, unparsed `--field` value.
        raw: String,
    },
    /// The type segment isn't one of the canonical spellings the
    /// analyzer accepts.
    #[error("unknown type '{raw}'; valid types: {}", valid.join(", "))]
    BadType {
        /// The offending type segment, as given.
        raw: String,
        /// The canonical type names that would have been accepted.
        valid: Vec<&'static str>,
    },
    /// The cardinality segment wasn't `one` or `many`.
    #[error("unknown cardinality '{raw}'; valid: one, many")]
    BadCardinality {
        /// The offending cardinality segment, as given.
        raw: String,
    },
    /// A view template was empty — neither `--template` nor
    /// `--template-file` supplied any content. No builder in this
    /// module produces this variant directly; it exists for the CLI
    /// wiring (a later task) to construct once it has resolved the
    /// template source and found it empty.
    #[error("the view template is empty; pass --template <html> or --template-file <path>")]
    EmptyTemplate,
    /// An element tag that a browser would refuse to register.
    #[error("'{raw}' is not a usable custom element name: {reason}")]
    BadElementTag {
        /// The offending tag, as given.
        raw: String,
        /// Which rule it broke, phrased for a terminal.
        reason: &'static str,
    },
    /// A `method:` key that would not survive contact with a browser.
    #[error("'{raw}' is not a usable method name: {reason}")]
    BadMethodKey {
        /// The offending key, as given.
        raw: String,
        /// Which rule it broke, phrased for a terminal.
        reason: &'static str,
    },
    /// A named method carried no source.
    #[error("the '{key}' method is empty")]
    EmptyMethod {
        /// The method key whose source was blank.
        key: String,
    },
    /// An element was authored with no methods at all.
    #[error(
        "an element needs at least one method; pass --method <name>=<js> or --method-file <name>=<path>"
    )]
    NoMethods,
    /// An element was authored without a description.
    #[error("an element needs a description; pass --description <text>")]
    NoDescription,
    /// An attribute default named something no element could carry.
    #[error("'{raw}' is not a usable attribute name: {reason}")]
    BadAttributeName {
        /// The offending name, as given.
        raw: String,
        /// Which rule it broke, phrased for a terminal.
        reason: &'static str,
    },
}

/// The types a field may have, as the notation writes them. One is taken in
/// any case, and by the names earlier releases had (`UnsignedInteger`,
/// `signed-integer`).
const VALID_TYPES: &[&str] = &["text", "entity", "natural", "integer", "float", "boolean"];

/// Parse a raw `--field field:type:cardinality` flag value.
pub fn parse_attr_spec(raw: &str) -> Result<NewField, AuthoringError> {
    let parts: Vec<&str> = raw.split(':').collect();
    let [field, ty, card] = parts.as_slice() else {
        return Err(AuthoringError::BadAttrSpec { raw: raw.into() });
    };
    let lowered = ty.to_ascii_lowercase().replace('-', "");
    let kind = match &*lowered {
        "unsignedinteger" => "natural",
        "signedinteger" => "integer",
        other => VALID_TYPES
            .iter()
            .find(|valid| **valid == other)
            .ok_or_else(|| AuthoringError::BadType {
                raw: (*ty).into(),
                valid: VALID_TYPES.to_vec(),
            })?,
    };
    if !matches!(*card, "one" | "many") {
        return Err(AuthoringError::BadCardinality {
            raw: (*card).into(),
        });
    }
    Ok(NewField {
        name: (*field).into(),
        kind: kind.into(),
        many: *card == "many",
    })
}

/// Custom element names a browser reserves for SVG/MathML, which
/// contain a hyphen but can never be registered.
const RESERVED_ELEMENT_TAGS: &[&str] = &[
    "annotation-xml",
    "color-profile",
    "font-face",
    "font-face-src",
    "font-face-uri",
    "font-face-format",
    "font-face-name",
    "missing-glyph",
];

/// Check `tag` against the rules a browser applies before it will
/// register a custom element: it must start with an ASCII lowercase
/// letter, contain a hyphen, carry no uppercase, and not be one of
/// the reserved SVG/MathML names.
///
/// This is deliberately narrower than the spec's full
/// `PotentialCustomElementName` grammar, which also admits most
/// non-ASCII characters. A tag rejected here is still a name we can
/// refuse to author with a clear message; a tag accepted here is one
/// every browser will take.
pub fn validate_element_tag(tag: &str) -> Result<(), AuthoringError> {
    let bad = |reason| {
        Err(AuthoringError::BadElementTag {
            raw: tag.to_owned(),
            reason,
        })
    };
    if tag.is_empty() {
        return bad("it is empty");
    }
    if !tag.starts_with(|c: char| c.is_ascii_lowercase()) {
        return bad("it must start with a lowercase ASCII letter");
    }
    if !tag.contains('-') {
        return bad("it must contain a hyphen, e.g. tally-widget");
    }
    if tag
        .chars()
        .any(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.' | '_')))
    {
        return bad("it may only contain lowercase ASCII letters, digits, '-', '.' and '_'");
    }
    if RESERVED_ELEMENT_TAGS.contains(&tag) {
        return bad("it is reserved for SVG/MathML");
    }
    Ok(())
}

/// The method keys the runtime dispatches rather than installing on the
/// element. Everything else in a `method:` dictionary becomes a method
/// on the element.
///
/// Four come from the DOM lifecycle. The last two are the runtime's
/// own: a definition can be replaced while its instances are live, and
/// `released` / `swapped` are the outgoing and incoming halves of that
/// handover.
pub const LIFECYCLE_METHODS: &[&str] = &[
    "connected",
    "disconnected",
    "adopted",
    "attribute-changed",
    "released",
    "swapped",
];

/// The reserved key whose value is a class factory. When present the
/// runtime registers the class it returns instead of the generated
/// wrapper — the escape hatch for what a method table cannot say.
pub const DEFINE_METHOD: &str = "define";

/// Members a custom method must not shadow. Installing `remove` or
/// `click` on the prototype breaks the element in ways that surface
/// far from the cause, so the name is refused at authoring time.
///
/// The inherited chain (EventTarget -> Node -> Element -> HTMLElement)
/// down to the members an author plausibly reaches for; it is a guard
/// against the likely collisions, not a proof of their absence, since
/// the real prototype grows with the platform. The runtime repeats the
/// check against the live prototype, which is exact.
///
/// Members whose real spelling holds an acronym (`innerHTML`,
/// `outerHTML`) are unreachable anyway: a kebab key camel-cases to
/// `innerHtml`, which shadows nothing. They are listed for the reader,
/// not because a key could hit them.
const RESERVED_MEMBERS: &[&str] = &[
    "addEventListener",
    "after",
    "animate",
    "append",
    "appendChild",
    "attachInternals",
    "attachShadow",
    "attributes",
    "before",
    "blur",
    "childNodes",
    "children",
    "classList",
    "className",
    "click",
    "cloneNode",
    "closest",
    "connectedCallback",
    "contains",
    "dataset",
    "dispatchEvent",
    "focus",
    "getAttribute",
    "hasAttribute",
    "hidden",
    "id",
    "innerHTML",
    "innerText",
    "insertBefore",
    "matches",
    "nodeName",
    "nodeType",
    "outerHTML",
    "parentElement",
    "parentNode",
    "prepend",
    "querySelector",
    "querySelectorAll",
    "remove",
    "removeAttribute",
    "removeChild",
    "removeEventListener",
    "replaceChild",
    "replaceWith",
    "setAttribute",
    "shadowRoot",
    "slot",
    "style",
    "tagName",
    "textContent",
    "title",
    "toggleAttribute",
];

/// The JS property name a method key installs on the element:
/// `attribute-changed` -> `attributeChanged`, `bump` -> `bump`.
///
/// Keys stay kebab in the data — matching every other tonk key — and
/// become camelCase on the prototype so `el.myMethod()` is callable
/// JS, which `el['my-method']()` is not.
pub fn method_property(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut upper = false;
    for c in key.chars() {
        if c == '-' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// Check one `method:` key: kebab-cased, and not a name that would
/// shadow an `HTMLElement` member once camelCased.
pub fn validate_method_key(key: &str) -> Result<(), AuthoringError> {
    let bad = |reason| {
        Err(AuthoringError::BadMethodKey {
            raw: key.to_owned(),
            reason,
        })
    };
    if key.is_empty() {
        return bad("it is empty");
    }
    if !key.starts_with(|c: char| c.is_ascii_lowercase()) {
        return bad("it must start with a lowercase ASCII letter");
    }
    if key
        .chars()
        .any(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
    {
        return bad("it may only contain lowercase ASCII letters, digits and '-'");
    }
    if RESERVED_MEMBERS.contains(&method_property(key).as_str()) {
        return bad("it would shadow a member every HTML element already has");
    }
    Ok(())
}

/// Check what `tonk element add` was given, before it is written.
pub fn check_element(
    tag: &str,
    description: &str,
    texts: &Texts<'_>,
) -> Result<(), AuthoringError> {
    validate_element_tag(tag)?;
    if description.trim().is_empty() {
        return Err(AuthoringError::NoDescription);
    }
    if texts.methods.is_empty() {
        return Err(AuthoringError::NoMethods);
    }
    // An accessor lands on the prototype the way a method does.
    for (key, source) in [texts.methods, texts.getters, texts.setters].concat() {
        validate_method_key(&key)?;
        if source.trim().is_empty() {
            return Err(AuthoringError::EmptyMethod { key });
        }
    }
    for (name, _) in texts.attributes {
        validate_attribute_name(name)?;
    }
    Ok(())
}

/// Refuse an attribute name a browser would not let an element carry.
///
/// The HTML parser's own rule, minus the exotic middle: an attribute
/// name may not contain whitespace, a quote, `>`, `/` or `=`, and may
/// not be empty. Kept narrow rather than mirroring the full grammar —
/// anything stricter would refuse names (`data-*`, `aria-*`, a bare
/// `count`) that authors legitimately use.
fn validate_attribute_name(name: &str) -> Result<(), AuthoringError> {
    let bad = |reason: &'static str| {
        Err(AuthoringError::BadAttributeName {
            raw: name.to_owned(),
            reason,
        })
    };
    if name.is_empty() {
        return bad("it is empty");
    }
    if name
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '>' | '/' | '='))
    {
        return bad("an attribute name may not contain whitespace, quotes, '>', '/' or '='");
    }
    Ok(())
}

/// The document that makes the pages of `models` the home of the space, each
/// the relation of a concept, `xyz.tonk/todo`: the home is drawn by a view of
/// its own, and the name `tonk/space`, which the space is opened by, refers to
/// it.
///
/// `before` are the rules that drew the home until now, which it takes the
/// place of.
pub fn home(models: &[(&str, &str)], before: &[String]) -> String {
    let mut out = String::new();
    for rule in before {
        let _ = writeln!(out, "(uninstall {rule})");
    }
    let page = |model: &str| format!("[:tonk-display {{:model :{model}}}]");
    let pages: Vec<String> = match models {
        [(_, model)] => vec![page(model)],
        models => models
            .iter()
            .map(|(name, model)| {
                let name = crate::shape::quote(name);
                format!("[:section [:h2 {name}] {}]", page(model))
            })
            .collect(),
    };
    let _ = write!(
        out,
        "(concept :{SPACE_HOME} :the {SPACE_HOME_RELATION} :as {{:subject entity}} \
           @description \"The page a space opens on.\")\n\
         (concept :replica/subject :the dialog.replica/subject :as entity)\n\
         (rule (deduce (?this :{SPACE_HOME} {{:subject ?subject}}))\n  \
           (?this :replica/subject ?subject :in :session))\n\
         (concept :space-home-view/ui :the {SPACE_HOME_VIEW} :as {{:html any}})\n\
         (view/html (?this :space-home-view/ui ?view)\n  \
           (?this :{SPACE_HOME} _)\n  (?view = [:div {}]))\n\
         (concept :name/referent :the db.name/referent :as entity)\n\
         (assert (id:tonk/space :name/referent :{SPACE_HOME_RELATION}))\n",
        pages.join(" ")
    );
    out
}

/// The name of the concept `tonk space home` keys the home by.
pub const SPACE_HOME: &str = "space/home";
/// The relation it is stored by, which the name `tonk/space` refers to.
pub const SPACE_HOME_RELATION: &str = "xyz.tonk.space/home";
/// The relation its view is: where a page looks for the `ui` of
/// [`SPACE_HOME_RELATION`], and where a space moved from 0.5 has its home's.
pub const SPACE_HOME_VIEW: &str = "xyz.tonk.space.home.view/ui";

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        let owned = |(name, text): &(&str, &str)| ((*name).to_owned(), (*text).to_owned());
        pairs.iter().map(owned).collect()
    }

    #[dialog_common::test]
    fn it_reads_a_field_by_its_type_in_any_case() {
        for (raw, kind) in [
            ("title:text:one", "text"),
            ("title:Natural:one", "natural"),
            ("title:UnsignedInteger:one", "natural"),
            ("title:signed-integer:one", "integer"),
            ("title:FLOAT:one", "float"),
        ] {
            let field = parse_attr_spec(raw).unwrap();
            assert_eq!(
                (&*field.name, &*field.kind, field.many),
                ("title", kind, false)
            );
        }
        assert!(parse_attr_spec("tag:text:many").unwrap().many);
    }

    #[dialog_common::test]
    fn it_refuses_a_field_it_cannot_read() {
        let error = parse_attr_spec("title:string:one").unwrap_err();
        assert!(matches!(error, AuthoringError::BadType { .. }), "{error:?}");
        assert!(error.to_string().contains("natural"), "{error}");
        let error = parse_attr_spec("title:text:some").unwrap_err();
        assert!(
            matches!(error, AuthoringError::BadCardinality { .. }),
            "{error:?}"
        );
        for raw in ["title", "title:text", "title:text:one:more"] {
            let error = parse_attr_spec(raw).unwrap_err();
            assert!(
                matches!(error, AuthoringError::BadAttrSpec { .. }),
                "{error:?}"
            );
        }
    }

    #[dialog_common::test]
    fn it_refuses_tags_a_browser_would_refuse() {
        for tag in [
            "",
            "tally",
            "Tally-widget",
            "1-tally",
            "tally-wid get",
            "font-face",
        ] {
            let error = validate_element_tag(tag).unwrap_err();
            assert!(
                matches!(error, AuthoringError::BadElementTag { .. }),
                "{tag}: {error:?}"
            );
        }
        validate_element_tag("tally-widget.v2_a").unwrap();
    }

    #[dialog_common::test]
    fn it_refuses_method_keys_no_element_should_have() {
        assert_eq!(method_property("attribute-changed"), "attributeChanged");
        for key in [
            "",
            "Bump",
            "bump!",
            "remove",
            "get-attribute",
            "text-content",
        ] {
            let error = validate_method_key(key).unwrap_err();
            assert!(
                matches!(error, AuthoringError::BadMethodKey { .. }),
                "{key}: {error:?}"
            );
        }
        for key in ["connected", "attribute-changed", "bump"] {
            validate_method_key(key).unwrap();
        }
    }

    #[dialog_common::test]
    fn it_checks_an_element_before_it_is_written() {
        let methods = texts(&[("connected", "(self) => 1")]);
        let whole = Texts {
            methods: &methods,
            ..Default::default()
        };
        check_element("tally-widget", "A tally", &whole).unwrap();

        let error = check_element("tally-widget", " ", &whole).unwrap_err();
        assert!(matches!(error, AuthoringError::NoDescription), "{error:?}");
        let none = Texts::default();
        let error = check_element("tally-widget", "A tally", &none).unwrap_err();
        assert!(matches!(error, AuthoringError::NoMethods), "{error:?}");

        let blank = texts(&[("value", " ")]);
        let error = check_element(
            "tally-widget",
            "A tally",
            &Texts {
                getters: &blank,
                ..whole
            },
        );
        let error = error.unwrap_err();
        assert!(
            matches!(error, AuthoringError::EmptyMethod { .. }),
            "{error:?}"
        );
        let shadow = texts(&[("click", "(self, next) => 1")]);
        let error = check_element(
            "tally-widget",
            "A tally",
            &Texts {
                setters: &shadow,
                ..whole
            },
        );
        let error = error.unwrap_err();
        assert!(
            matches!(error, AuthoringError::BadMethodKey { .. }),
            "{error:?}"
        );
        let spaced = texts(&[("start at", "0")]);
        let error = check_element(
            "tally-widget",
            "A tally",
            &Texts {
                attributes: &spaced,
                ..whole
            },
        );
        let error = error.unwrap_err();
        assert!(
            matches!(error, AuthoringError::BadAttributeName { .. }),
            "{error:?}"
        );
    }
}
