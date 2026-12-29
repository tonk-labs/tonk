//! A view drawn for a page: kept where its data is, and said as the
//! operations that draw it there.
//!
//! [`Drawing::step`] gives what changed since the last, in the contract of
//! [`dialog_html::wire`], which the page applies in order. An event of the
//! page comes back as what it read ([`Event`]), and [`Drawing::send`] is the
//! command its binding stands for, built from the row as it is now: the page
//! names no command and no value of the row.

use std::collections::BTreeSet;
use std::str::FromStr as _;

use dialog_corpus::{Entity, Value};
use dialog_html::wire::{WireHost, WireOp};
use dialog_html::{Fired, HtmlMount};
use dialog_notation::live::{Live, Reader};
use dialog_notation::view::followed::{self, Followed};
use dialog_notation::view::mount::{Frame, Mount};
use dialog_notation::view::places::Places;
use dialog_notation::{Analyzer, Syntax};
use dialog_repository::Stack;
use serde::{Deserialize, Serialize};

use crate::{Failed, policies};

/// What a page asks to be drawn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shown {
    /// The concept it is of, by its whole name, `xyz.tonk/member`.
    pub model: String,
    /// Which of the concept's views: `ui`, `label`, `directory`.
    pub view: String,
    /// The one entity to draw, or none for all the view draws.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
}

impl Shown {
    /// The relation the view is held under: `xyz.tonk.member.view/ui`.
    pub fn relation(&self) -> String {
        format!("{}.view/{}", self.model.replace('/', "."), self.view)
    }

    /// The question that asks for it. It calls the relation by a name of its
    /// own, since a view is found by its relation, whatever name the branch
    /// gives that; and it is never written.
    fn select(&self) -> Result<String, Failed> {
        let plain = |text: &str| {
            let word = |at: char| at.is_ascii_alphanumeric() || "-_.".contains(at);
            !text.is_empty() && text.chars().all(word)
        };
        if !self.model.split('/').all(plain) {
            return Err(refused("concept's name", &self.model));
        }
        if !plain(&self.view) {
            return Err(refused("view's name", &self.view));
        }
        let entity = self.entity.as_deref().unwrap_or("?this");
        if let Some(given) = &self.entity {
            let is = Entity::from_str(given).map(Value::Entity);
            let read = dialog_notation::parse(given);
            if !matches!((is, read), (Ok(is), Ok(read)) if read == [Syntax::Constant(is.clone())]) {
                return Err(refused("entity", given));
            }
        }
        Ok(format!(
            "(concept :drawn/view :the {} :as {{:html any}})\n(select ({entity} :drawn/view ?view))",
            self.relation()
        ))
    }
}

fn refused(what: &str, given: &str) -> Failed {
    Failed::Branch(format!("`{given}` is no {what}"))
}

/// How a view stands on the page once it applied what it was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// It draws something.
    Ready,
    /// It is declared, and nothing it is of is there.
    Empty,
    /// The branch declares no such view.
    Undefined,
}

/// What a page applies next.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Drawn {
    /// How the view stands then.
    pub state: State,
    /// How many operations of the drawing the page has applied before these.
    pub from: usize,
    /// The operations, in order.
    pub ops: Vec<WireOp>,
}

/// An event a page sends back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// How many operations the page had applied when it fired.
    pub after: usize,
    /// The binding, and what the page read.
    pub fired: Fired,
}

/// The nodes a view is drawn as.
struct Page {
    mount: Mount,
    html: HtmlMount<WireHost>,
}

/// A view kept on a branch's stack for one page.
pub struct Drawing {
    live: Live,
    analyzer: Analyzer,
    select: String,
    followed: Option<Followed>,
    page: Option<Page>,
    /// The nodes that stand at the root.
    roots: BTreeSet<u32>,
    /// How many operations it has said, and how it stood after the last.
    said: usize,
    state: Option<State>,
    /// The binding an event fired on, and its element, until something is
    /// drawn there.
    unanswered: Option<(u32, u32)>,
}

fn failed(error: impl std::fmt::Display) -> Failed {
    Failed::Branch(error.to_string())
}

impl Drawing {
    /// `shown`, to be kept on `stack`. Nothing is read yet.
    pub fn new(stack: Stack, shown: &Shown) -> Result<Drawing, Failed> {
        let analyzer = Analyzer::new().map_err(failed)?;
        Ok(Drawing {
            live: Live::over(stack),
            analyzer: analyzer.with_policies(policies()),
            select: shown.select()?,
            followed: None,
            page: None,
            roots: BTreeSet::new(),
            said: 0,
            state: None,
            unanswered: None,
        })
    }

    /// What the page applies to show what the branch holds now, or none
    /// where it shows that already. After a failure the next step draws the
    /// view anew.
    pub async fn step<E: Reader>(&mut self, env: &E) -> Result<Option<Drawn>, Failed> {
        let stepped = self.ops(env).await;
        if stepped.is_err() {
            self.followed = None;
        }
        Ok(self.drawn(stepped?))
    }

    async fn ops<E: Reader>(&mut self, env: &E) -> Result<Vec<WireOp>, Failed> {
        let followed = match &mut self.followed {
            Some(followed) => followed,
            None => {
                let followed = self.live.follow(&self.analyzer, &self.select, env).await;
                self.followed.insert(followed.map_err(failed)?)
            }
        };
        match followed.poll(env).await.map_err(failed)? {
            followed::Shown::Unchanged => Ok(Vec::new()),
            followed::Shown::Changed(frame) => match &mut self.page {
                Some(page) => page.apply(frame),
                None => Err(failed("a view changed that was not drawn")),
            },
            followed::Shown::Drawn { places, frame } => {
                let page = self.page.insert(Page::new(*places)?);
                page.apply(frame)
            }
            // No view: the page is emptied of the one before.
            followed::Shown::Rows(_) => Ok(match self.page.take() {
                Some(_) => WireHost::new().take(),
                None => Vec::new(),
            }),
        }
    }

    /// Why no view is drawn, or what else there is to say of the one that is.
    pub fn told(&self) -> Vec<String> {
        let said = self.followed.iter().flat_map(Followed::said);
        said.map(|said| said.message.clone()).collect()
    }

    fn drawn(&mut self, ops: Vec<WireOp>) -> Option<Drawn> {
        for op in &ops {
            match op {
                WireOp::Begin { .. } => self.roots.clear(),
                WireOp::Place {
                    id, parent: None, ..
                } => {
                    self.roots.insert(*id);
                }
                WireOp::Remove { id, .. } => {
                    self.roots.remove(id);
                }
                _ => {}
            }
            let drew = |node: u32| match op {
                WireOp::Begin { .. } => true,
                WireOp::Set { id, .. } => *id == node,
                WireOp::Remove { dropped, .. } => dropped.contains(&node),
                _ => false,
            };
            self.unanswered = self.unanswered.filter(|(_, node)| !drew(*node));
        }
        let state = match (&self.page, self.roots.is_empty()) {
            (None, _) => State::Undefined,
            (_, true) => State::Empty,
            (_, false) => State::Ready,
        };
        let moved = self.state.replace(state) != Some(state);
        let from = self.said;
        self.said += ops.len();
        (moved || !ops.is_empty()).then_some(Drawn { state, from, ops })
    }

    /// The command `event` sends, as a document of it alone. None where the page had not applied every
    /// operation: what it showed may not be what the row holds now.
    ///
    /// The text reads back as the command and nothing else, whatever was
    /// typed into it. A value that has no such text, an entity with a
    /// parenthesis in it, is refused.
    pub fn send(&mut self, event: &Event) -> Result<Option<String>, Failed> {
        let Some(page) = self.page.as_ref().filter(|_| event.after == self.said) else {
            return Ok(None);
        };
        let binding = event.fired.binding;
        let node = page.html.element_of(binding);
        self.unanswered = node.map(|node| (binding, *node));
        let command = page.html.fired(&event.fired).map_err(failed)?;
        command.text().map(Some).map_err(failed)
    }

    /// What puts back the control the last event fired on as the data draws
    /// it, where nothing drawn since did: what an event that changed nothing
    /// leaves of what was typed.
    pub fn restore(&mut self) -> Option<Drawn> {
        let (binding, _) = self.unanswered.take()?;
        let page = self.page.as_mut()?;
        page.html.restore(binding).ok()??;
        let ops = page.html.host_mut().take();
        self.drawn(ops)
    }
}

impl Page {
    fn new(places: Places) -> Result<Page, Failed> {
        Ok(Page {
            mount: Mount::new(places.chains().to_vec()).map_err(failed)?,
            html: HtmlMount::new(WireHost::new(), places).map_err(failed)?,
        })
    }

    fn apply(&mut self, frame: Frame) -> Result<Vec<WireOp>, Failed> {
        let edits = self.mount.apply(frame).map_err(failed)?;
        self.html.apply(&edits).map_err(failed)?;
        Ok(self.html.host_mut().take())
    }
}
