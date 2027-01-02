//! The paths that lead to a branch's pages, and the page an address opens.
//!
//! What a path is and which page an address opens is [`dialog_router`]'s. Tonk
//! adds which paths came with a library, which the space's own win over, and
//! where the view of a page declared as a concept is held.

use std::collections::HashSet;
use std::pin::pin;

use base58::ToBase58 as _;
use dialog_corpus::{DialogCorpusError, Entity, Selector, Value};
use dialog_notation::live::Reader;
use dialog_repository::{Branch, StackEnv};
pub use dialog_router::AT;
use dialog_router::{Page, RouterError};
use futures_util::StreamExt as _;

use crate::Failed;

/// The relations that keep the version a library was installed at.
const INSTALLED: [&str; 2] = ["xyz.tonk.seed/install-version", "xyz.tonk.seed/version"];

/// What an address opens.
#[derive(Clone, Debug, PartialEq)]
pub struct Opened {
    /// The page.
    pub page: Page,
    /// The relation its view is held under.
    pub drawn: String,
    /// The address in parts, as the path is written, each variable's value in
    /// its place.
    pub at: Value,
    /// What each variable took, by its name.
    pub params: Vec<(String, String)>,
}

/// The paths of a branch.
#[derive(Clone, Debug, Default)]
pub struct Paths(dialog_router::Paths);

impl Paths {
    /// The paths `branch` holds. The most literal wins. Of two as literal the
    /// space's own wins over a library's, and then the one stored later.
    pub async fn of<E>(branch: &Branch, env: &E) -> Result<Paths, Failed>
    where
        E: Reader + StackEnv,
    {
        let (now, before) = futures_util::try_join!(
            installed(branch, INSTALLED[0], env),
            installed(branch, INSTALLED[1], env),
        )?;
        let library: HashSet<String> = now.into_iter().chain(before).collect();
        let paths = dialog_router::Paths::over_library(
            branch,
            |at| library.contains(&at.key_bytes().to_base58()),
            env,
        );
        Ok(Paths(paths.await.map_err(failed)?))
    }

    /// The page `address` opens, the part of a tab's path after its space.
    pub fn open(&self, address: &str) -> Option<Opened> {
        let opened = self.0.open(address)?;
        Some(Opened {
            drawn: drawn(&opened.page),
            page: opened.page,
            at: opened.at,
            params: opened.params,
        })
    }
}

fn failed(error: RouterError) -> Failed {
    Failed::Branch(error.to_string())
}

/// The versions `relation` holds in `branch`.
async fn installed<E>(branch: &Branch, relation: &str, env: &E) -> Result<Vec<String>, Failed>
where
    E: Reader + StackEnv,
{
    let failed = |error: DialogCorpusError| failed(error.into());
    let versions = Selector::new().the(relation.parse().map_err(failed)?);
    let versions = branch.claims().select(versions).perform(env).await;
    let mut versions = pin!(versions.map_err(|error| failed(error.into()))?);
    let mut held = Vec::new();
    while let Some(version) = versions.next().await {
        let version = version.and_then(|version| version.to_owned());
        if let Value::String(version) = version.map_err(failed)?.is {
            held.push(version);
        }
    }
    Ok(held)
}

/// The relation the view of `page` is held under: its own where it is a view,
/// and that of the view of its concept, `xyz.tonk.hub.view/ui`, where the two
/// are declared apart.
fn drawn(page: &Page) -> String {
    let concept: &Entity = &page.concept;
    let concept = concept.as_str();
    let concept = concept.strip_suffix(':').unwrap_or(concept);
    if page.view {
        return concept.to_owned();
    }
    format!("{}.view/ui", concept.replace('/', "."))
}

#[cfg(test)]
mod tests;
