//! `tonk render <route>`: a page of the space as HTML text.
//!
//! [`tonk_render`] draws it. This reads for it from the active branch, or
//! from the branch of this space that a display names.

use std::collections::BTreeMap;

use async_trait::async_trait;
use dialog_reactor::BranchSession;
use tonk_document::drawing::Shown;
use tonk_document::names::Concept;
use tonk_render::{Drawn, Host, RenderError, first, named, told};

pub use tonk_render::RenderRoute;

use crate::site::TonkSite;

impl TonkSite {
    /// The branch a display says it is of, `main` or `main@did:key:z6Mk`, or
    /// the active one where it says none. Another space is not here.
    async fn place(&self, place: Option<&str>) -> Result<BranchSession, RenderError> {
        let read = |error: dialog_reactor::ReactorError| RenderError::Read(error.to_string());
        let Some(place) = place else {
            return self.branch_to_read().await.map_err(read);
        };
        let (branch, space) = match place.split_once('@') {
            Some((branch, space)) => (branch, Some(space)),
            None => (place, None),
        };
        let own = self.repository.did().to_string();
        if space.is_some_and(|space| space != own) {
            return Err(RenderError::Elsewhere(place.into()));
        }
        self.named_branch_to_read(branch).await.map_err(read)
    }
}

#[async_trait(?Send)]
impl Host for TonkSite {
    async fn draw(&self, place: Option<&str>, shown: &Shown) -> Result<Drawn, RenderError> {
        let session = self.place(place).await?;
        first(session.state.stack(), shown, &self.operator).await
    }

    async fn concepts(
        &self,
        place: Option<&str>,
    ) -> Result<BTreeMap<String, Vec<Concept>>, RenderError> {
        let session = self.place(place).await?;
        named(session.state.stack(), &self.operator).await
    }

    async fn rows(&self, place: Option<&str>, question: &str) -> Result<Vec<String>, RenderError> {
        let session = self.place(place).await?;
        told(session.state.stack(), question, &self.operator).await
    }
}

/// `route` of `site` as HTML text.
pub async fn render(site: &TonkSite, route: &RenderRoute) -> Result<String, RenderError> {
    tonk_render::render(site, route).await
}

/// The displays drawing `route` of `site` mounts.
pub async fn outline(
    site: &TonkSite,
    route: &RenderRoute,
) -> Result<tonk_render::Outline, RenderError> {
    tonk_render::outline(site, route).await
}

/// A leading slash addresses the branch's route table. Bare names keep the
/// entity@model!view shorthand, including qualified names with a slash.
pub async fn render_target(site: &TonkSite, target: &str) -> Result<String, RenderError> {
    if target.starts_with('/') {
        let session = site.place(None).await?;
        tonk_render::Visit::new(site, session.state.stack(), &site.operator, target)
            .await?
            .render()
            .await
    } else {
        render(site, &RenderRoute::parse(target)?).await
    }
}

/// Describe the same page that `render_target` draws.
pub async fn outline_target(
    site: &TonkSite,
    target: &str,
) -> Result<tonk_render::Outline, RenderError> {
    if target.starts_with('/') {
        let session = site.place(None).await?;
        tonk_render::Visit::new(site, session.state.stack(), &site.operator, target)
            .await?
            .outline()
            .await
    } else {
        outline(site, &RenderRoute::parse(target)?).await
    }
}
