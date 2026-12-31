//! Resolve a branch-relative URL and draw it in a private session.
use std::collections::BTreeMap;

use async_trait::async_trait;
use dialog_corpus::{Cardinality, Changes, Entity, Update, Value};
use dialog_effects::authority::{Identify, OperatorExt as _};
use dialog_notation::live::Reader;
use dialog_repository::{Stack, StackEnv, schema::Replica, session_layer};
use tonk_document::{
    drawing::Shown,
    names::Concept,
    paths::{AT, Paths},
};
use tonk_schema::Site;

use crate::{Drawn, Host, Outline, RenderError, RenderRoute, draw, first, named, read, told};

/// A page and its session facts, kept apart from other visits to the same branch.
pub struct Visit<'a, H, E> {
    host: &'a H,
    env: &'a E,
    stack: Stack,
    route: RenderRoute,
    /// The relation the page's view is held under.
    drawn: String,
    path: String,
    /// How a display in the page says that it is of this branch: `main@did:…`.
    own: String,
}

impl<'a, H: Host, E: Reader + StackEnv> Visit<'a, H, E> {
    /// Open the page the branch holds a path to, as a tab opens it.
    pub async fn new(
        host: &'a H,
        source: &Stack,
        env: &'a E,
        target: &str,
    ) -> Result<Self, RenderError> {
        let (path, anchor) = target.split_once('#').unwrap_or((target, ""));
        let path = path.split('?').next().unwrap_or_default();
        let primary = source.primary();
        let paths = Paths::of(primary, env).await.map_err(read)?;
        let opened = paths
            .open(path)
            .ok_or_else(|| RenderError::NoRoute(path.into()))?;
        let concept = &opened.page.concept;
        let site: Entity = "site:render".parse().map_err(read)?;
        let operator = Identify.perform(env).await.map_err(read)?;
        let repo = primary.of().to_string();
        let replica = Replica::new(operator.profile().clone(), primary.of().clone());
        let mut facts = Changes::new();
        facts.assert(Site::new(
            site.clone(),
            path.into(),
            anchor.into(),
            repo.clone(),
            primary.name().into(),
            replica.this,
            opened.page.name.clone(),
            concept.clone(),
            primary.name().into(),
        ));
        facts.record(
            "xyz.tonk.site/repo".parse().map_err(read)?,
            site.clone(),
            Value::String(repo),
            Cardinality::One,
        );
        // The path in parts, which a page's condition reads what stands in its
        // address from, and the relation its view is held under.
        for (relation, is) in [
            (AT, opened.at.clone()),
            ("xyz.tonk.site/drawn", Value::String(opened.drawn.clone())),
        ] {
            let relation = relation.parse().map_err(read)?;
            facts.record(relation, site.clone(), is, Cardinality::One);
        }
        for (key, text) in &opened.params {
            let field = format!("xyz.tonk.site/{key}").parse().map_err(read)?;
            if facts.records(None, &field, &site) {
                continue;
            }
            // One called `entity` is one, as in a tab, and is left out where it
            // is none.
            let value = match (key.as_str(), text.parse()) {
                ("entity", Ok(entity)) => Value::Entity(entity),
                ("entity", Err(_)) => continue,
                _ => Value::String(text.clone()),
            };
            facts.record(field, site.clone(), value, Cardinality::One);
        }
        // A clone shares its session. Restore a snapshot instead so cancellation
        // and concurrent draws need no cleanup on the caller's stack.
        let stack = primary
            .stack()
            .restore(source.backup())
            .perform(env)
            .await
            .map_err(read)?;
        let session = stack.session(&session_layer()).map_err(read)?;
        // A restored session can already contain captures for this site.
        session.retain_entities(|entity| entity != &site);
        session.apply(facts).map_err(read)?;
        let own = format!("{}@{}", primary.name(), primary.of());
        let route = RenderRoute {
            model: concept.as_str().trim_end_matches(':').into(),
            entity: Some(site.to_string()),
            view: None,
        };
        Ok(Self {
            host,
            env,
            stack,
            route,
            drawn: opened.drawn,
            path: target.into(),
            own,
        })
    }

    /// Where a display at `place` is read, unless it is on the page's branch:
    /// that one is read with the visit's facts, as it is in a tab.
    fn elsewhere<'p>(&self, place: Option<&'p str>) -> Option<&'p str> {
        place.filter(|place| *place != self.own)
    }

    /// Draw this page as HTML.
    pub async fn render(&self) -> Result<String, RenderError> {
        draw::render_held(self, &self.route, Some(&self.drawn)).await
    }

    /// Keep the original URL as the route that recreates the visit.
    pub async fn outline(&self) -> Result<Outline, RenderError> {
        let mut tree = draw::outline_held(self, &self.route, Some(&self.drawn)).await?;
        tree.route = self.path.clone();
        Ok(tree)
    }
}

#[async_trait(?Send)]
impl<H: Host, E: Reader + StackEnv> Host for Visit<'_, H, E> {
    async fn draw(&self, place: Option<&str>, shown: &Shown) -> Result<Drawn, RenderError> {
        if let Some(place) = self.elsewhere(place) {
            self.host.draw(Some(place), shown).await
        } else {
            first(&self.stack, shown, self.env).await
        }
    }

    async fn concepts(
        &self,
        place: Option<&str>,
    ) -> Result<BTreeMap<String, Vec<Concept>>, RenderError> {
        if let Some(place) = self.elsewhere(place) {
            self.host.concepts(Some(place)).await
        } else {
            named(&self.stack, self.env).await
        }
    }

    async fn rows(&self, place: Option<&str>, question: &str) -> Result<Vec<String>, RenderError> {
        if let Some(place) = self.elsewhere(place) {
            self.host.rows(Some(place), question).await
        } else {
            told(&self.stack, question, self.env).await
        }
    }
}
