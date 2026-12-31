//! A route drawn, with the displays in it.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;

use dialog_corpus::Value;
use dialog_html::HtmlNode;
use dialog_notation::phase::{Claim, Type};
use dialog_notation::{Parameters, Syntax, parse};
use tonk_document::drawing::{Shown, State};
use tonk_document::names::Concept;

use crate::outline::{ITEM_LIMIT, Outline, OutlineItem};
use crate::tree::{Tree, attribute, tags};
use crate::{Host, RenderError, RenderRoute};

/// How deep displays are drawn in one another.
const DEPTH: usize = 16;

/// Most characters of a record an outline gives.
const TEXT_LIMIT: usize = 240;

/// `route` as HTML text, with every display in it. One of them that is not
/// drawn is an error of the whole.
pub async fn render<H: Host>(host: &H, route: &RenderRoute) -> Result<String, RenderError> {
    render_held(host, route, None).await
}

/// [`render`] of a view held under `relation`, where that is not its
/// concept's by name: a page written as one form is its own view.
pub(crate) async fn render_held<H: Host>(
    host: &H,
    route: &RenderRoute,
    relation: Option<&str>,
) -> Result<String, RenderError> {
    let route = home(host, route).await?;
    let mut walk = Walk::new(host, false);
    let mut html = String::new();
    let drawn = walk.display(&route, relation, None, &mut html).await;
    drawn.1.map(|()| html)
}

/// The displays drawing `route` mounts, as a tree.
///
/// One in it that is not drawn keeps its place with the error, so it hides
/// none beside it. `route` itself not being drawn is an error.
pub async fn outline<H: Host>(host: &H, route: &RenderRoute) -> Result<Outline, RenderError> {
    outline_held(host, route, None).await
}

/// [`outline`] of a view held under `relation`, as [`render_held`] draws it.
pub(crate) async fn outline_held<H: Host>(
    host: &H,
    route: &RenderRoute,
    relation: Option<&str>,
) -> Result<Outline, RenderError> {
    let resolved = home(host, route).await?;
    let mut walk = Walk::new(host, true);
    let drawn = walk
        .display(&resolved, relation, None, &mut String::new())
        .await;
    let (mut outline, drawn) = drawn;
    outline.model = route.model.clone();
    drawn.map(|()| outline)
}

/// `route`, or what it stands for where it is of [`HOME`]: the concept the
/// name refers to, of the replica that is read, as a page mounts it.
async fn home<H: Host>(host: &H, route: &RenderRoute) -> Result<RenderRoute, RenderError> {
    let mut route = route.clone();
    if route.model != HOME {
        return Ok(route);
    }
    let home = host.rows(None, NAMED).await?;
    let Some(home) = home.first().and_then(|row| said(row)) else {
        return Ok(route);
    };
    route.model = home.to_string().trim_matches(':').into();
    if route.entity.is_none() {
        let replicas = host.rows(None, REPLICA).await?;
        route.entity = replicas.first().and_then(|row| subject(row));
    }
    Ok(route)
}

/// What a space's home refers to. It declares what it asks by, as every
/// question here does: a short name alone is refused where a person has a
/// concept that shortens to the same.
const NAMED: &str = "(concept :name/referent :the db.name/referent :as entity)\n\
                     (select (id:tonk/space :name/referent ?home))";

/// The replica that is read.
const REPLICA: &str = "(concept :replica/subject :the dialog.replica/subject :as entity)\n\
                       (select (?replica :replica/subject ?space :in :session))";

/// What a space's home is called: its name refers to the concept that is it.
pub const HOME: &str = "tonk/space";

type Concepts = BTreeMap<String, Vec<Concept>>;

/// What a page is drawn with.
struct Walk<'h, H> {
    host: &'h H,
    /// Whether it is for an outline: one display that is not drawn is told
    /// of on it, and each lists its records.
    outline: bool,
    /// The displays being drawn, the outermost first.
    within: Vec<(Option<String>, Shown)>,
    /// The concepts of each place read so far.
    concepts: BTreeMap<Option<String>, Concepts>,
}

impl<'h, H: Host> Walk<'h, H> {
    fn new(host: &'h H, outline: bool) -> Self {
        Walk {
            host,
            outline,
            within: Vec::new(),
            concepts: BTreeMap::new(),
        }
    }

    /// Draw `route`, read at `place`, at the end of `html`. Its view is held
    /// under `relation`, where that is not its concept's by name.
    async fn display(
        &mut self,
        route: &RenderRoute,
        relation: Option<&str>,
        place: Option<&str>,
        html: &mut String,
    ) -> (Outline, Result<(), RenderError>) {
        let mut node = Outline::new(route, place);
        let drawn = self.drawn(route, relation, place, html, &mut node).await;
        if let Err(error) = &drawn {
            node.error = Some(error.to_string());
        }
        (node, drawn)
    }

    async fn drawn(
        &mut self,
        route: &RenderRoute,
        relation: Option<&str>,
        place: Option<&str>,
        html: &mut String,
        node: &mut Outline,
    ) -> Result<(), RenderError> {
        if let Some(entity) = &route.entity
            && !entity.contains(':')
        {
            return Err(RenderError::NoEntity(entity.clone()));
        }
        // A view may be of a relation that is no concept, `xyz.tonk/table`:
        // it is found by the name alone, as the page finds it.
        let concept = self.concept(&route.model, place).await?;
        let mut full = route.clone();
        full.model = match &concept {
            Some(concept) => concept.claim.the.clone(),
            None => route.model.trim_start_matches(':').into(),
        };
        node.route = full.to_string();
        if let Some(concept) = &concept {
            node.concept = Some(full.model.clone());
            node.name = Some(concept.claim.name.clone());
            node.description = concept.description.clone();
        }

        let shown = Shown {
            model: full.model.clone(),
            view: full.view().to_string(),
            entity: full.entity.clone(),
            relation: relation.map(String::from),
        };
        if self.within.len() >= DEPTH {
            return Err(RenderError::Depth(DEPTH));
        }
        let here = (place.map(String::from), shown);
        if self.within.contains(&here) {
            return Err(RenderError::Cycle(full.to_string()));
        }
        let drawn = self.host.draw(place, &here.1).await?;
        if drawn.state == State::Undefined && concept.is_none() {
            return Err(RenderError::NoConcept(here.1.model));
        }
        if drawn.state == State::Undefined {
            return Err(RenderError::NoView {
                model: here.1.model,
                view: here.1.view,
                said: drawn.said,
            });
        }
        let ready = drawn.state == State::Ready;
        let tree = Tree::of(drawn.ops)?;

        self.within.push(here);
        let nested = self
            .nodes(&tree, tree.roots(), place, html, &mut node.children)
            .await;
        self.within.pop();
        nested?;

        if self.outline {
            match (&full.entity, concept) {
                (Some(_), _) => node.records = usize::from(ready),
                (None, Some(concept)) => self.records(&concept.claim, place, node).await?,
                (None, None) => {}
            }
        }
        Ok(())
    }

    /// Write the nodes `ids` of `tree`, and draw each display among them.
    fn nodes<'a>(
        &'a mut self,
        tree: &'a Tree,
        ids: &'a [u32],
        place: Option<&'a str>,
        html: &'a mut String,
        displays: &'a mut Vec<Outline>,
    ) -> Pin<Box<dyn Future<Output = Result<(), RenderError>> + 'a>> {
        Box::pin(async move {
            for id in ids {
                let (node, children) = tree.node(*id)?;
                let (open, close) = tags(node)?;
                html.push_str(&open);
                let held = html.len();
                // One with no model is of nothing yet, and stays as it is.
                let nested = nested(node);
                if let Some(route) = &nested {
                    // One that says nothing of where is read where the one
                    // around it is.
                    let place = attribute(node, "with").or(place);
                    let relation = attribute(node, "relation");
                    let (outline, drawn) = self.display(route, relation, place, html).await;
                    displays.push(outline);
                    if let Err(error) = drawn {
                        if !self.outline {
                            return Err(error);
                        }
                        html.truncate(held);
                    }
                }
                // What stands in for a view that draws nothing.
                if nested.is_none() || html.len() == held {
                    self.nodes(tree, children, place, html, displays).await?;
                }
                html.push_str(&close);
            }
            Ok(())
        })
    }

    /// The concept `name` stands for at `place`, if it is one.
    async fn concept(
        &mut self,
        name: &str,
        place: Option<&str>,
    ) -> Result<Option<Concept>, RenderError> {
        let key = place.map(String::from);
        if !self.concepts.contains_key(&key) {
            let read = self.host.concepts(place).await?;
            self.concepts.insert(key.clone(), read);
        }
        Ok(find(&self.concepts[&key], name)?.cloned())
    }

    /// The records of `claim`, on `node`.
    async fn records(
        &self,
        claim: &Claim,
        place: Option<&str>,
        node: &mut Outline,
    ) -> Result<(), RenderError> {
        let rows = self.host.rows(place, &question(claim)).await?;
        let mut seen = BTreeSet::new();
        let records: Vec<(String, String)> = rows
            .into_iter()
            .filter_map(|text| Some((subject(&text)?, text)))
            .filter(|(entity, _)| seen.insert(entity.clone()))
            .collect();
        node.records = records.len();
        let ui = Shown {
            model: claim.the.clone(),
            view: "ui".into(),
            entity: records.first().map(|(entity, _)| entity.clone()),
            relation: None,
        };
        // The list itself may be the `ui` view, which then draws one too.
        if records.is_empty() || self.host.draw(place, &ui).await?.state == State::Undefined {
            return Ok(());
        }
        let shows = |entity: &str| {
            let mut displays = node.children.iter();
            displays.any(|display| {
                display.error.is_none()
                    && display.entity.as_deref() == Some(entity)
                    && display.concept.as_deref() == Some(&*claim.the)
            })
        };
        let items = records.into_iter().filter(|(entity, _)| !shows(entity));
        let items = items.filter_map(|(entity, text)| {
            let route = RenderRoute {
                model: claim.the.clone(),
                entity: Some(entity.clone()),
                view: None,
            };
            let said = route.to_string();
            // An entity with `@` or `!` in it has no route that reads back.
            (RenderRoute::parse(&said).ok()? == route).then(|| OutlineItem {
                route: said,
                entity,
                text: cut(text),
            })
        });
        node.items = items.take(ITEM_LIMIT).collect();
        Ok(())
    }
}

/// What the element `node` displays, where it is a display of something.
fn nested(node: &HtmlNode) -> Option<RenderRoute> {
    let HtmlNode::Element { tag, .. } = node else {
        return None;
    };
    let said = |name| attribute(node, name).map(String::from);
    (tag == "tonk-display").then_some(())?;
    Some(RenderRoute {
        model: said("model")?,
        entity: said("entity"),
        view: said("view"),
    })
}

/// The concept `name` says: its relation, its short name, or the last part
/// of a record's, `todo` for `tonk/todo`.
fn find<'a>(concepts: &'a Concepts, name: &str) -> Result<Option<&'a Concept>, RenderError> {
    let name = name.trim_start_matches(':');
    let all = || concepts.values().flatten();
    if let Some(found) = all().find(|one| one.claim.the == name) {
        return Ok(Some(found));
    }
    if let Some(found) = concepts.get(name).and_then(|named| named.first()) {
        return Ok(Some(found));
    }
    let last = |claim: &Claim| claim.name.rsplit('/').next() == Some(name);
    let fits = all().filter(|one| matches!(one.claim.value, Type::Record(_)) && last(&one.claim));
    let fits: BTreeMap<&str, &Concept> = fits.map(|one| (&*one.claim.name, one)).collect();
    match fits.len() {
        0 | 1 => Ok(fits.into_values().next()),
        _ => Err(RenderError::Ambiguous {
            name: name.into(),
            fits: fits.into_keys().map(Into::into).collect(),
        }),
    }
}

/// The question that answers with every record of `claim`, which it declares.
fn question(claim: &Claim) -> String {
    let declared = claim.spelled();
    let Type::Record(members) = &claim.value else {
        return format!("{declared}\n(select (?this :{} ?value))", claim.name);
    };
    let members = members.iter().map(|(name, member)| match member.optional {
        true => format!(":{name} (option ?{name})"),
        false => format!(":{name} ?{name}"),
    });
    let members = members.collect::<Vec<_>>().join(" ");
    format!("{declared}\n(select (?this :{} {{{members}}}))", claim.name)
}

/// The entity the row `text` is of.
fn subject(text: &str) -> Option<String> {
    match row(text)?.0 {
        Syntax::Constant(Value::Entity(entity)) => Some(entity.to_string()),
        _ => None,
    }
}

/// The value the row `text` ends in.
fn said(text: &str) -> Option<Syntax> {
    row(text)?.1.items.pop()
}

fn row(text: &str) -> Option<(Syntax, Parameters)> {
    match parse(text).ok()?.pop()? {
        Syntax::Application(of, said) => Some((*of, said)),
        _ => None,
    }
}

fn cut(text: String) -> String {
    match text.char_indices().nth(TEXT_LIMIT) {
        Some((at, _)) => format!("{}...", &text[..at]),
        None => text,
    }
}
