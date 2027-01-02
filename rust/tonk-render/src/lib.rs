//! A page of a space drawn as HTML text, without a browser.
//!
//! [`render`] draws the view a [`RenderRoute`] names, and every
//! `tonk-display` in what it drew, each in its place. [`outline`] gives the
//! same displays as a tree, each with the route that draws it alone.
//!
//! A view is found and drawn by [`tonk_document::drawing`], which a page in a
//! browser is drawn by too, so both show the same. Where it is read from is
//! the [`Host`]'s: the command line tool has one space, a worker many.

mod draw;
mod outline;
mod route;
mod tree;
mod visit;
pub use visit::Visit;

use std::collections::BTreeMap;

use async_trait::async_trait;
use dialog_notation::live::Reader;
use dialog_repository::Stack;
use tonk_document::Document;
use tonk_document::drawing::{Drawing, Shown, State};
use tonk_document::names::{self, Concept};

pub use dialog_html::wire::WireOp;
pub use draw::{HOME, outline, render};
pub use outline::{ITEM_LIMIT, Outline, OutlineItem};
pub use route::RenderRoute;

/// Why a page is not drawn.
#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    /// The branch declares no route for this path.
    #[error("no route matched `{0}`")]
    NoRoute(String),
    /// The route is not one.
    #[error("{0}")]
    Route(String),
    /// The branch could not be read, or not be drawn from.
    #[error("{0}")]
    Read(String),
    /// A display is of a space or a branch that cannot be read here.
    #[error("`{0}` is not here")]
    Elsewhere(String),
    /// Nothing declares the concept.
    #[error("no concept matched `{0}`")]
    NoConcept(String),
    /// Two concepts end in the name.
    #[error("`{name}` is {}; say which", .fits.join(" and "))]
    Ambiguous {
        /// The name as given.
        name: String,
        /// The names it may stand for.
        fits: Vec<String>,
    },
    /// The concept has no view of the name, or one that cannot be drawn.
    #[error("no view `{view}` found for `{model}`{}", .said.iter().map(|said| format!("\n{said}")).collect::<String>())]
    NoView {
        /// The concept's relation.
        model: String,
        /// The view's name.
        view: String,
        /// What is said of it, where something is wrong with it.
        said: Vec<String>,
    },
    /// What a display is of is no entity.
    #[error("no entity named `{0}`; one is written like task:one or did:key:z6Mk")]
    NoEntity(String),
    /// Displays are nested deeper than is drawn.
    #[error("displays are nested more than {0} deep")]
    Depth(usize),
    /// A view shows itself.
    #[error("`{0}` shows itself")]
    Cycle(String),
}

/// A view as it is drawn first.
#[derive(Clone, Debug)]
pub struct Drawn {
    /// How it stands.
    pub state: State,
    /// The operations that draw it, in order.
    pub ops: Vec<WireOp>,
    /// What is said of it, a view that is not drawn above all.
    pub said: Vec<String>,
}

/// Where displays are read from.
///
/// `place` is what a display says it is of in `:with`, `main@did:key:z6Mk`,
/// or none for where the page is. [`first`], [`named`] and [`told`] answer
/// from a branch's stack.
#[async_trait(?Send)]
pub trait Host {
    /// `shown` as it is drawn first.
    async fn draw(&self, place: Option<&str>, shown: &Shown) -> Result<Drawn, RenderError>;
    /// The concepts there, by their short names.
    async fn concepts(
        &self,
        place: Option<&str>,
    ) -> Result<BTreeMap<String, Vec<Concept>>, RenderError>;
    /// The rows `question` answers with, as notation.
    async fn rows(&self, place: Option<&str>, question: &str) -> Result<Vec<String>, RenderError>;
}

fn read(error: impl std::fmt::Display) -> RenderError {
    RenderError::Read(error.to_string())
}

/// [`Host::draw`] of a branch's stack.
pub async fn first<E: Reader>(stack: &Stack, shown: &Shown, env: &E) -> Result<Drawn, RenderError> {
    let mut drawing = Drawing::new(stack.clone(), shown).map_err(read)?;
    let (state, ops) = match drawing.step(env).await.map_err(read)? {
        Some(drawn) => (drawn.state, drawn.ops),
        None => (State::Undefined, Vec::new()),
    };
    let said = drawing.told();
    Ok(Drawn { state, ops, said })
}

/// [`Host::concepts`] of a branch's stack.
pub async fn named<E: Reader>(
    stack: &Stack,
    env: &E,
) -> Result<BTreeMap<String, Vec<Concept>>, RenderError> {
    names::concepts(stack, env).await.map_err(read)
}

/// [`Host::rows`] of a branch's stack.
pub async fn told<E: Reader>(
    stack: &Stack,
    question: &str,
    env: &E,
) -> Result<Vec<String>, RenderError> {
    let document = Document::check(stack, question, env).await.map_err(read)?;
    let mut rows = Vec::new();
    for block in document.ask(stack, env).await {
        if let Some(error) = block.error {
            return Err(RenderError::Read(error));
        }
        rows.extend(block.results.into_iter().map(|row| row.text));
    }
    Ok(rows)
}
