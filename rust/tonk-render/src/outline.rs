//! The displays of a page, as a tree.

use crate::RenderRoute;

/// One display of a page.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Outline {
    /// The display as `entity@model!view`, which [`RenderRoute::parse`]
    /// reads back to draw it alone. Its model is the concept's relation
    /// once that is known, which every display takes.
    pub route: String,
    /// The model as the display named it.
    pub model: String,
    /// The relation of the concept it is of: `xyz.tonk/todo`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concept: Option<String>,
    /// The concept's short name: `tonk/todo`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What is said of the concept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The entity shown; absent for a display of them all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    /// The view, where the display names one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    /// Where it is read, where that is not where the page is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub with: Option<String>,
    /// How many records it is of: one, or none where the view draws nothing
    /// of the entity, or as many as the concept has.
    pub records: usize,
    /// Why it is not drawn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The displays in it, in the order of the page.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Outline>,
    /// Of a display of them all, the records of the concept, each with the
    /// route that shows it alone, where the concept has a `ui` view to show
    /// one by. One that a display in it shows is left out: that display has
    /// its route. At most [`ITEM_LIMIT`]; `records` says how many there are.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<OutlineItem>,
}

/// One record of a display of them all.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct OutlineItem {
    /// The record as `entity@model`, which draws it alone.
    pub route: String,
    /// Its entity.
    pub entity: String,
    /// The record as notation, to tell it from the others. Long text is cut
    /// short.
    pub text: String,
}

/// Most records a display of them all lists.
pub const ITEM_LIMIT: usize = 100;

impl Outline {
    pub(crate) fn new(route: &RenderRoute, with: Option<&str>) -> Outline {
        Outline {
            route: route.to_string(),
            model: route.model.clone(),
            concept: None,
            name: None,
            description: None,
            entity: route.entity.clone(),
            view: route.view.clone(),
            with: with.map(Into::into),
            records: 0,
            error: None,
            children: Vec::new(),
            items: Vec::new(),
        }
    }
}
