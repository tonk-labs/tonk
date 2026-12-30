//! Resolve a branch-relative URL and draw it in a private session.
use std::collections::BTreeMap;

use async_trait::async_trait;
use dialog_corpus::{Cardinality, Changes, Entity, Update, Value};
use dialog_effects::authority::{Identify, OperatorExt as _};
use dialog_notation::live::Reader;
use dialog_query::{Output as _, Query, Term};
use dialog_repository::{Stack, schema::Replica, session_layer};
use tonk_document::{drawing::Shown, names::Concept};
use tonk_schema::{Route, Site};

use crate::{Drawn, Host, Outline, RenderError, RenderRoute, first, named, read, told};

/// A page and its session facts, kept apart from other visits to the same branch.
pub struct Visit<'a, H, E> {
    host: &'a H,
    env: &'a E,
    stack: Stack,
    route: RenderRoute,
    path: String,
    /// How a display in the page says that it is of this branch: `main@did:…`.
    own: String,
}

impl<'a, H: Host, E: Reader> Visit<'a, H, E> {
    /// Look up the route in memory. Decode captures only after matching so that
    /// an escaped slash inside an entity stays in its segment.
    pub async fn new(
        host: &'a H,
        source: &Stack,
        env: &'a E,
        target: &str,
    ) -> Result<Self, RenderError> {
        let (path, anchor) = target.split_once('#').unwrap_or((target, ""));
        let path = path.split('?').next().unwrap_or_default();
        let primary = source.primary();
        let mut routes = primary
            .select(Query::<Route> {
                this: Term::var("this"),
                path: Term::var("path"),
                concept: Term::var("concept"),
            })
            .perform(env)
            .try_vec()
            .await
            .map_err(read)?;
        // As in the worker, a user route wins a tie with an old pinned route.
        routes.sort_by_key(|route| {
            let id = route.this.as_str();
            (
                matches!(
                    id,
                    "id:tonk:route/space"
                        | "id:tonk:route/adhoc"
                        | "id:tonk:route/artifact"
                        | "id:tonk:route/directory"
                ),
                route.this.clone(),
            )
        });
        let mut router = tonk_router::Router::new();
        for route in routes {
            if let Ok(pattern) = tonk_router::Route::parse_pattern(&route.path.0) {
                router.insert(pattern, route);
            }
        }
        let matched = router
            .recognize(path)
            .map_err(|_| RenderError::NoRoute(path.into()))?;
        let concept = &matched.value.concept.0;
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
            matched.value.this.clone(),
            concept.clone(),
            primary.name().into(),
        ));
        facts.record(
            "xyz.tonk.site/repo".parse().map_err(read)?,
            site.clone(),
            Value::String(repo),
            Cardinality::One,
        );
        for (key, raw) in matched.params.iter() {
            let field = format!("xyz.tonk.site/{key}").parse().map_err(read)?;
            if facts.records(None, &field, &site) {
                continue;
            }
            // One that is escaped wrongly is taken as it stands, as a tab's is.
            let text =
                urlencoding::decode(raw).map_or_else(|_| raw.into(), |text| text.into_owned());
            let value = if key == "entity" {
                Value::Entity(text.parse().map_err(|_| RenderError::NoEntity(text))?)
            } else {
                Value::String(text)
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
        crate::render(self, &self.route).await
    }

    /// Keep the original URL as the route that recreates the visit.
    pub async fn outline(&self) -> Result<Outline, RenderError> {
        let mut tree = crate::outline(self, &self.route).await?;
        tree.route = self.path.clone();
        Ok(tree)
    }
}

#[async_trait(?Send)]
impl<H: Host, E: Reader> Host for Visit<'_, H, E> {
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
