//! The parsed render route — the `{entity}@{model}!{view}` shorthand
//! shared by the SW/display routes and `tonk render`.

use crate::RenderError;

/// A parsed render route.
///
/// Grammar (mirrors the SW/display route shorthand):
/// - `/{model}` — the model's `directory`.
/// - `/{entity}@{model}` — a single entity of the model.
/// - `/{entity}@{model}!{view}` — a single entity, explicit view.
/// - `/{model}!{view}` — all of the model, through an explicit view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderRoute {
    /// The concept: its relation, `xyz.tonk/person`, or a name that is
    /// short for one, `tonk/person` or `person`.
    pub model: String,
    /// The entity to draw. `None` => what the view draws of them all.
    pub entity: Option<String>,
    /// Which of the concept's views (`label`, `title`, …). `None` => `ui`
    /// of an entity, and `directory` of them all.
    pub view: Option<String>,
}

impl RenderRoute {
    /// The view it asks for: `ui` of an entity and `directory` of them all,
    /// where it names none.
    pub fn view(&self) -> &str {
        match (&self.view, &self.entity) {
            (Some(view), _) => view,
            (None, Some(_)) => "ui",
            (None, None) => "directory",
        }
    }

    /// Parse a route string. Leading `/` is optional. The `entity`
    /// is the part before `@`; the `view` is the part after `!`.
    pub fn parse(input: &str) -> Result<Self, RenderError> {
        let invalid = |msg: String| RenderError::Route(msg);
        let s = input.strip_prefix('/').unwrap_or(input);
        if s.is_empty() {
            return Err(invalid("empty render route".into()));
        }
        // Split off the view (`!view`) first, from the end.
        let (head, view) = match s.split_once('!') {
            Some((h, v)) if !v.is_empty() => (h, Some(v.to_string())),
            Some((_, _)) => return Err(invalid("route has a trailing `!` with no view".into())),
            None => (s, None),
        };
        // Then split entity@model.
        let (entity, model) = match head.split_once('@') {
            Some((e, m)) if !e.is_empty() && !m.is_empty() => (Some(e.to_string()), m.to_string()),
            Some(_) => return Err(invalid(format!("route `{input}` has an empty side of `@`"))),
            None => (None, head.to_string()),
        };
        Ok(RenderRoute {
            model,
            entity,
            view,
        })
    }
}

/// Writes the shorthand [`RenderRoute::parse`] reads, without the
/// leading `/`.
impl std::fmt::Display for RenderRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(entity) = &self.entity {
            write!(f, "{entity}@")?;
        }
        f.write_str(&self.model)?;
        if let Some(view) = &self.view {
            write!(f, "!{view}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[dialog_common::test]
    fn it_writes_the_shorthand_it_parses() {
        for input in [
            "person",
            "alice@person",
            "did:key:zABC@person!card",
            "person!directory",
        ] {
            let route = RenderRoute::parse(input).unwrap();
            assert_eq!(route.to_string(), input);
            assert_eq!(RenderRoute::parse(&route.to_string()).unwrap(), route);
        }
    }
    #[cfg(target_arch = "wasm32")]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test_configure!(run_in_browser);

    #[dialog_common::test]
    fn it_parses_a_bare_model_route() {
        let r = RenderRoute::parse("/person").unwrap();
        assert_eq!(r.model, "person");
        assert_eq!(r.entity, None);
        assert_eq!(r.view, None);
    }

    #[dialog_common::test]
    fn it_parses_entity_at_model() {
        let r = RenderRoute::parse("alice@person").unwrap();
        assert_eq!(r.model, "person");
        assert_eq!(r.entity.as_deref(), Some("alice"));
        assert_eq!(r.view, None);
    }

    #[dialog_common::test]
    fn it_parses_entity_at_model_bang_view() {
        let r = RenderRoute::parse("/alice@person!card").unwrap();
        assert_eq!(r.model, "person");
        assert_eq!(r.entity.as_deref(), Some("alice"));
        assert_eq!(r.view.as_deref(), Some("card"));
    }

    #[dialog_common::test]
    fn it_parses_directory_with_view() {
        let r = RenderRoute::parse("person!directory").unwrap();
        assert_eq!(r.model, "person");
        assert_eq!(r.entity, None);
        assert_eq!(r.view.as_deref(), Some("directory"));
    }

    #[dialog_common::test]
    fn it_keeps_a_did_key_entity_uri() {
        let r = RenderRoute::parse("did:key:zABC@person").unwrap();
        assert_eq!(r.entity.as_deref(), Some("did:key:zABC"));
        assert_eq!(r.model, "person");
    }

    #[dialog_common::test]
    fn it_rejects_empty_and_malformed_routes() {
        assert!(RenderRoute::parse("").is_err());
        assert!(RenderRoute::parse("/").is_err());
        assert!(RenderRoute::parse("@person").is_err());
        assert!(RenderRoute::parse("alice@").is_err());
        assert!(RenderRoute::parse("person!").is_err());
    }
}
