//! A view kept for a page that draws it.
//!
//! A page asks for one by the model, the view's name and the entity
//! ([`Ask`]). [`View::step`] says what the page does next: the operations
//! that draw it, those of each later change, or that it cannot be drawn and
//! why. The page's `applier.js` (`dialog_html::wire`) applies them.
//!
//! An event the page sends back is the command its element was given, built
//! from the row as it stands ([`View::command`]). An event is refused where that
//! command changed after what the page had applied: the person was shown
//! another. Whatever else of the view changed since does not matter. A worker
//! that a browser stopped keeps no view, and the next one draws another: an
//! event that waited meanwhile is taken where that posts exactly the same.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use dialog_corpus::{Entity, Relation, Value};
use dialog_html::wire::{WireHost, WireOp};
use dialog_html::{Command, Datum, Fired, HtmlMount, HtmlNode, Refused};
use dialog_notation::live::{Live, Reader};
use dialog_notation::view::leveled::Leveled;
use dialog_notation::view::mount::{Edit, Mount};
use dialog_notation::view::places::Places;
use dialog_notation::view::shape::{Subscription, is_view};
use dialog_notation::{Analyzer, Checked, Step, Syntax, check_on};
use dialog_query::DeductiveRule;
use dialog_repository::{EphemeralRevision, Revision, Stack};
use serde::{Deserialize, Serialize};

use crate::facts::{Asked, Facts, facts};
use crate::rows::{Row, Rows};
use crate::{Failed, Said, Severity, names, policies};

/// The view drawn of an entity where none is named, and of no entity.
const NAMED: [&str; 2] = ["ui", "directory"];

/// What a page asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// The concept's relation, `xyz.tonk.account/name`.
    pub model: String,
    /// The view's name, `ui` of an entity and `directory` of none where it
    /// is left out.
    pub view: Option<String>,
    /// The entity it is drawn of. A view of none names its subject itself.
    pub entity: Option<Entity>,
    /// The relation the view is held under, `/` and its name included, where
    /// that is not its model's by the view's name: a page written as one form
    /// is its own, `concept.notes/index`.
    pub relation: Option<String>,
    /// Whether the page would show why nothing is drawn of the entity. To say
    /// it, the branch is read each time it moved.
    pub why: bool,
}

impl Ask {
    /// The relation of its model and of the view, `xyz.tonk.account.name` with
    /// `.view/ui` where it names none itself. `None` where they can be the
    /// names of none.
    fn relations(&self) -> Option<(String, String)> {
        let model = self.model.strip_prefix(':').unwrap_or(&self.model);
        let (domain, name) = model.split_once('/')?;
        let default = NAMED[usize::from(self.entity.is_none())];
        let view = self.view.as_deref().unwrap_or(default);
        // They are put in a text that is read.
        let plain = |part: &str| {
            let plain = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
            !part.is_empty() && part.chars().all(plain)
        };
        if ![domain, name, view].into_iter().all(plain) || !domain.contains('.') {
            return None;
        }
        let view = match &self.relation {
            Some(relation) => {
                let (domain, name) = relation.split_once('/')?;
                if ![domain, name].into_iter().all(plain) {
                    return None;
                }
                relation.clone()
            }
            None => format!("{domain}.{name}.view/{view}"),
        };
        let relation = |the: &str| the.parse::<Relation>().is_ok();
        (relation(model) && relation(&view)).then(|| (model.to_owned(), view))
    }
}

/// What a branch does not hold of what a page asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Missing {
    /// It declares no such concept.
    Model,
    /// It declares the concept, and holds no view of that name.
    View,
}

/// What a page does next, as it is sent one.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Frame {
    /// Applies these.
    Ops(Ops),
    /// Draws what it draws in place of a view, until one is there.
    Absent {
        /// What is missing.
        absent: Missing,
        /// What the model says of the entity, where it is there to say it.
        #[serde(skip_serializing_if = "Option::is_none")]
        facts: Option<Facts>,
    },
    /// Says why nothing is drawn: it follows operations that leave no node,
    /// of an entity.
    Undrawn {
        /// What the view reads of the entity, and what of it is lacking.
        undrawn: Facts,
    },
    /// Says why the view there is cannot be drawn.
    Refused {
        /// The reasons.
        refused: Vec<Said>,
    },
}

/// Operations of one drawing of a view, in order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Ops {
    /// The drawing. A page that holds another forgets it: `from` is 0.
    #[serde(with = "dialog_html::wire::nonce")]
    pub nonce: u64,
    /// How many came before them.
    pub from: usize,
    /// They themselves, the first of a drawing `Begin`.
    pub ops: Vec<WireOp>,
    /// They begin a drawing that stands for a view the branch does not hold.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default: bool,
}

/// An event a page sends back.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Event {
    /// The drawing the page holds.
    #[serde(with = "dialog_html::wire::nonce")]
    pub nonce: u64,
    /// How many operations of it the page applied.
    pub after: usize,
    /// What the page read off the event.
    pub fired: Fired,
    /// Whether it was fired under an earlier drawing than the page holds, as
    /// one is that waited while the worker started again: the binding's
    /// number is another's here.
    #[serde(default)]
    pub waited: bool,
}

/// A view as the engine maintains it, and as the page holds it.
struct Drawn {
    leveled: Leveled,
    mount: Mount,
    html: HtmlMount<WireHost>,
    nonce: u64,
    /// How many operations were made of it.
    made: usize,
    /// What each event the page can send would send, by its binding.
    sends: HashMap<u32, Sends>,
    rows: Rows,
    /// The nodes that stand in the page's root.
    roots: HashSet<u32>,
    /// What the page was told of why there is none.
    undrawn: Option<Facts>,
}

/// What an event of the page would send, but for what the page reads of it.
struct Sends {
    /// How many things the page reads.
    reads: usize,
    command: Result<Command, Refused>,
    /// How many operations a page has applied that shows it.
    since: usize,
}

impl Drawn {
    fn new(stack: &Stack, subscription: &Subscription, model: &str) -> Result<Drawn, String> {
        let said = |error: &dyn std::fmt::Display| error.to_string();
        let places = Places::shaped(&subscription.shaped, &policies()).map_err(|e| said(&e))?;
        let leveled = Live::over(stack.clone()).watch(subscription);
        let leveled = leveled.map_err(|e| said(&e))?;
        let mount = Mount::new(leveled.chains().to_vec()).map_err(|e| said(&e))?;
        let html = HtmlMount::new(WireHost::new(), places).map_err(|e| said(&e))?;
        Ok(Drawn {
            leveled,
            mount,
            html,
            nonce: nonce(),
            made: 0,
            sends: HashMap::new(),
            rows: Rows::new(&subscription.shaped, model),
            roots: HashSet::new(),
            undrawn: None,
        })
    }

    /// The operations of what changed since the last step.
    async fn step<E: Reader>(&mut self, env: &E) -> Result<Vec<WireOp>, String> {
        let frame = self.leveled.poll(env).await.map_err(|e| e.to_string())?;
        let edits = self.mount.apply(frame).map_err(|e| e.to_string())?;
        // What a drawing begins with, before any edit.
        let mut ops = self.html.host_mut().take();
        for edit in &edits {
            let applied = self.html.apply(std::slice::from_ref(edit));
            applied.map_err(|e| e.to_string())?;
            let drawn = self.html.host_mut().take();
            self.rows.follow(edit, &drawn);
            ops.extend(drawn);
        }
        self.sent(&edits, &ops);
        Ok(ops)
    }

    /// Keep what each event would send after `edits`, which `ops` draw. A
    /// change of it alone draws nothing, so the operations do not say it.
    fn sent(&mut self, edits: &[Edit], ops: &[WireOp]) {
        let since = self.made + ops.len();
        let html = &self.html;
        let command = |binding: u32, reads: usize| {
            let data = vec![Datum::Absent; reads];
            html.fired(&Fired {
                binding,
                data,
                command: None,
            })
        };
        let changes = |edit: &Edit| matches!(edit, Edit::Set { .. } | Edit::Remove { .. });
        if edits.iter().any(changes) {
            self.sends.retain(|binding, sends| {
                let now = command(*binding, sends.reads);
                if sends.command != now {
                    sends.command = now;
                    sends.since = since;
                }
                html.element_of(*binding).is_some()
            });
        }
        for op in ops {
            match op {
                WireOp::Place {
                    id, parent: None, ..
                } => drop(self.roots.insert(*id)),
                WireOp::Remove { id, .. } => drop(self.roots.remove(id)),
                _ => {}
            }
            let (WireOp::Create { node, .. } | WireOp::Set { node, .. }) = op else {
                continue;
            };
            let HtmlNode::Element { events, .. } = node else {
                continue;
            };
            for event in events.iter().filter(|event| event.posts) {
                let reads = event.reads.len();
                self.sends.entry(event.binding).or_insert_with(|| Sends {
                    reads,
                    command: command(event.binding, reads),
                    since,
                });
            }
        }
    }

    /// `ops` as the next of it; none where nothing changed.
    fn made(&mut self, ops: Vec<WireOp>) -> Option<Ops> {
        let from = self.made;
        self.made += ops.len();
        (!ops.is_empty()).then_some(Ops {
            nonce: self.nonce,
            from,
            ops,
            default: false,
        })
    }
}

/// A drawing's name: greater than that of each before it, those of an earlier
/// start of the program too.
fn nonce() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = dialog_common::time::now().duration_since(dialog_common::time::UNIX_EPOCH);
    let now = now.map(|now| now.as_nanos() as u64).unwrap_or_default();
    let next = |last: u64| Some(now.max(last + 1));
    let last = LAST.try_update(Ordering::Relaxed, Ordering::Relaxed, next);
    now.max(last.unwrap_or_default() + 1)
}

/// How a view stands.
enum State {
    /// It was not looked for yet.
    New,
    /// It cannot be drawn, which the page was told.
    Undrawn(Frame),
    /// It can, and is, unless its drawing could not follow a change.
    Kept(Box<Subscription>, Option<Box<Drawn>>),
}

/// Where a branch and each layer kept in memory beside it stand.
pub(crate) type Stands = (Option<Revision>, Vec<EphemeralRevision>);

/// A view kept for one page.
pub struct View {
    stack: Stack,
    ask: Ask,
    state: State,
    /// Where the branch stood when it was last read why there is nothing to
    /// draw. Until it moves the answer is the same.
    pub(crate) read: Option<Stands>,
    /// Whether what is drawn stands for a view the branch does not hold.
    default: bool,
}

impl View {
    /// What `ask` asks for, of the branch `stack` is over. Nothing is read.
    pub fn new(stack: Stack, ask: Ask) -> View {
        View {
            stack,
            ask,
            state: State::New,
            read: None,
            default: false,
        }
    }

    /// Where the branch stands now.
    fn stands_at(&self) -> Stands {
        let layers = self.stack.layers();
        let layers = layers.iter().filter_map(|name| self.stack.layer(name));
        let layers = layers.filter_map(|layer| Some(layer.ephemeral()?.revision()));
        (self.stack.primary().revision(), layers.collect())
    }

    /// What the page does next; `None` where nothing changed. `defined` says
    /// that a view was defined, or taken back, since the last step.
    ///
    /// A drawing that cannot follow a change is started over. On an error the
    /// branch could not be read, and the next step tries again.
    pub async fn step<E: Reader>(
        &mut self,
        defined: bool,
        env: &E,
    ) -> Result<Option<Frame>, Failed> {
        let kept = matches!(self.state, State::Kept(..));
        if !kept || defined {
            let at = Some(self.stands_at());
            if !defined && self.read == at && matches!(self.state, State::Undrawn(_)) {
                return Ok(None);
            }
            match find(&self.stack, &self.ask, env).await? {
                Err(frame) => {
                    self.read = at;
                    if matches!(&self.state, State::Undrawn(told) if *told == frame) {
                        return Ok(None);
                    }
                    self.state = State::Undrawn(frame.clone());
                    return Ok(Some(frame));
                }
                Ok((found, default)) => {
                    self.default = default;
                    match &self.state {
                        State::Kept(held, _) if same(held, &found) => {}
                        _ => self.state = State::Kept(Box::new(found), None),
                    }
                }
            }
        }
        let State::Kept(subscription, kept) = &mut self.state else {
            return Ok(None);
        };
        if let Some(drawn) = kept
            && let Ok(ops) = drawn.step(env).await
        {
            return Ok(drawn.made(ops).map(Frame::Ops));
        }
        *kept = None;
        self.read = None;
        let model = self.ask.model.trim_start_matches(':');
        let mut drawn = Drawn::new(&self.stack, subscription, model).map_err(Failed::Branch)?;
        let ops = drawn.step(env).await.map_err(Failed::Branch)?;
        let ops = drawn.made(ops);
        *kept = Some(Box::new(drawn));
        let default = self.default;
        Ok(ops.map(|ops| Frame::Ops(Ops { default, ..ops })))
    }

    /// Why the drawing that stands is empty, where the page was not told yet:
    /// what a view of an entity reads of it, and what of that is lacking.
    /// Nothing is read for a page that did not ask for it.
    pub async fn undrawn<E: Reader>(&mut self, env: &E) -> Result<Option<Frame>, Failed> {
        if !self.ask.why {
            return Ok(None);
        }
        let at = Some(self.stands_at());
        let (State::Kept(subscription, Some(drawn)), Some(entity)) =
            (&mut self.state, &self.ask.entity)
        else {
            return Ok(None);
        };
        if !drawn.roots.is_empty() {
            drawn.undrawn = None;
            self.read = None;
            return Ok(None);
        }
        if self.read == at {
            return Ok(None);
        }
        let asked = Asked::by(&subscription.shaped);
        let undrawn = facts(&self.stack, entity, &asked, env).await?;
        self.read = at;
        if undrawn == drawn.undrawn {
            return Ok(None);
        }
        drawn.undrawn = undrawn.clone();
        Ok(undrawn.map(|undrawn| Frame::Undrawn { undrawn }))
    }

    /// Which entity each row of the drawing that stands is of, by the nodes
    /// the page has after the operations made of it.
    pub fn rows(&self) -> Vec<Row> {
        match &self.state {
            State::Kept(_, Some(drawn)) => drawn.rows.all(),
            _ => Vec::new(),
        }
    }

    /// How many operations were made of the drawing that stands, and its
    /// name.
    pub fn stands(&self) -> Option<(u64, usize)> {
        match &self.state {
            State::Kept(_, Some(drawn)) => Some((drawn.nonce, drawn.made)),
            _ => None,
        }
    }

    /// The command that `event` sends, with what fired as one of a binding of
    /// this drawing; or why it sends none.
    ///
    /// One that waited is of the binding that posts the same command on the
    /// same record with the same values, and of none by its number.
    pub fn command(&self, event: &Event) -> Result<(Fired, Syntax), String> {
        let State::Kept(_, Some(drawn)) = &self.state else {
            return Err("the view is not drawn".into());
        };
        let Event { after, fired, .. } = event;
        let ours = event.nonce == drawn.nonce && *after <= drawn.made;
        let changed = drawn.sends.get(&fired.binding).map(|sends| sends.since);
        let binding = if ours && !event.waited && changed.is_none_or(|since| *after >= since) {
            Some(fired.binding)
        } else if ours && event.waited {
            drawn.html.posting(fired)
        } else {
            None
        };
        let fired = Fired {
            binding: binding.ok_or("it changed in the meantime")?,
            ..fired.clone()
        };
        let command = drawn
            .html
            .fired(&fired)
            .map_err(|error| error.to_string())?;
        let command = command.send().map_err(|error| error.to_string())?;
        Ok((fired, command))
    }

    /// The control of `fired` set as the data draws it: what an event that
    /// was refused leaves of what was typed. `None` where it is gone.
    pub fn put_back(&mut self, fired: &Fired) -> Option<Ops> {
        let State::Kept(_, Some(drawn)) = &mut self.state else {
            return None;
        };
        drawn.html.restore(fired.binding).ok().flatten()?;
        let ops = drawn.html.host_mut().take();
        drawn.made(ops)
    }

    /// What the page does once the command of `fired` landed: what changed,
    /// and the control set as the data draws it where nothing changed it.
    pub async fn landed<E: Reader>(
        &mut self,
        fired: &Fired,
        env: &E,
    ) -> Result<Option<Frame>, Failed> {
        let before = self.stands();
        let stepped = self.step(false, env).await?;
        let State::Kept(_, Some(drawn)) = &mut self.state else {
            return Ok(stepped);
        };
        if before.map(|(nonce, _)| nonce) != Some(drawn.nonce) {
            return Ok(stepped);
        }
        let ops = match &stepped {
            Some(Frame::Ops(ops)) => ops.ops.as_slice(),
            _ => &[],
        };
        let element = drawn.html.element_of(fired.binding).copied();
        let touches = |id: u32| {
            ops.iter().any(|op| match op {
                WireOp::Set { id: set, .. } => *set == id,
                WireOp::Remove { dropped, .. } => dropped.contains(&id),
                _ => false,
            })
        };
        if !element.is_some_and(|id| !touches(id)) {
            return Ok(stepped);
        }
        let restored = self.put_back(fired);
        Ok(match (stepped, restored) {
            (Some(Frame::Ops(mut ops)), Some(restored)) => {
                ops.ops.extend(restored.ops);
                Some(Frame::Ops(ops))
            }
            (stepped, restored) => stepped.or(restored.map(Frame::Ops)),
        })
    }
}

/// Whether `found` draws what `held` does. Each time a view is read the
/// variables of its rules are named anew, so the rules are compared by what
/// they are stored as, and the rest as it is written.
fn same(held: &Subscription, found: &Subscription) -> bool {
    let rules = |view: &Subscription| {
        let shaped = &view.shaped;
        let stored = shaped.stored.iter().map(|defined| &defined.rule);
        let rules = shaped.laid.iter().chain(stored);
        rules.map(DeductiveRule::this).collect::<Vec<_>>()
    };
    let (one, other) = (&held.shaped, &found.shaped);
    held.subject == found.subject
        && held.value == found.value
        && one.name == other.name
        && one.subject == other.subject
        && one.value == other.value
        && one.premises == other.premises
        && rules(held) == rules(found)
}

/// The view `ask` asks for, as `stack` holds it now; or what the page is told
/// instead.
async fn find<E: Reader>(
    stack: &Stack,
    ask: &Ask,
    env: &E,
) -> Result<Result<(Subscription, bool), Frame>, Failed> {
    let absent = |absent, facts| Ok(Err(Frame::Absent { absent, facts }));
    let Some((model, view)) = ask.relations() else {
        return absent(Missing::Model, None);
    };
    // The concept is said here, so that the branch need not call the view by
    // some name.
    let text = format!(
        "(concept :page/view :the {view} :as {{:html any}})\n\
         (select (?this :page/view {{:html ?view}}))"
    );
    let checked = checked(stack, &text, env).await?;
    let subscribed = checked.steps().iter().find_map(|step| match step {
        Step::Subscribed(asked) if is_view(&asked.shaped.value) => Some((**asked).clone()),
        _ => None,
    });
    if let Some(mut found) = subscribed {
        // It is not written in the text: not every entity can be.
        if let Some(entity) = &ask.entity {
            found.subject = Syntax::Constant(Value::Entity(entity.clone()));
        }
        // What the policy refuses is said now, not where it is drawn.
        return Ok(match Places::shaped(&found.shaped, &policies()) {
            Ok(_) => Ok((found, false)),
            Err(error) => Err(refused([error.to_string()])),
        });
    }
    // One that is there and cannot be drawn is not missing: a view stored by
    // another release, or by a peer.
    let said = checked.diagnostics().iter();
    let said: Vec<String> = said.map(|said| said.message.clone()).collect();
    if !said.is_empty() {
        return Ok(Err(refused(said)));
    }
    let declared = names::declares(stack, &model, env).await;
    if !declared.map_err(|e| Failed::Branch(e.to_string()))? {
        return absent(Missing::Model, None);
    }
    let said = match &ask.entity {
        Some(entity) => facts(stack, entity, &[Asked::of(&model)], env).await?,
        None if view.ends_with(".view/directory") => {
            let every = every(stack, &model, env).await?;
            return Ok(every.map(|every| (every, true)));
        }
        None => None,
    };
    absent(Missing::View, said)
}

/// The directory of a `model` that has none of its own: a display for each
/// entity it is of.
async fn every<E: Reader>(
    stack: &Stack,
    model: &str,
    env: &E,
) -> Result<Result<Subscription, Frame>, Failed> {
    let claims = names::related(stack, model, env).await;
    let claims = claims.map_err(|error| Failed::Branch(error.to_string()))?;
    let Some(claim) = claims.first() else {
        return Ok(Err(Frame::Absent {
            absent: Missing::View,
            facts: None,
        }));
    };
    let text = format!(
        "(concept :page/row :the {model} :as {})\n\
         (concept :page/view :the xyz.tonk.page.view/directory :as {{:html any}})\n\
         (view/html (page:directory :page/view ?view)\n  \
           (?this :page/row _)\n  \
           (?view = [:wa-carousel {{:class \"vertical seamless\" :pagination true \
             :orientation \"vertical\"}} ... \
             (distinct [:wa-carousel-item [:tonk-display {{:model :{model} :entity ?this}}]])]))\n\
         (select (?this :page/view {{:html ?view}}))",
        claim.value.form()
    );
    let checked = checked(stack, &text, env).await?;
    let asked = checked.steps().iter().find_map(|step| match step {
        Step::Subscribed(asked) if is_view(&asked.shaped.value) => Some((**asked).clone()),
        _ => None,
    });
    let said = checked.diagnostics().iter();
    Ok(asked.ok_or_else(|| refused(said.map(|said| said.message.clone()))))
}

/// A view that is there, and `said` is why it is not drawn.
fn refused(said: impl IntoIterator<Item = String>) -> Frame {
    let error = |message| Said {
        severity: Severity::Error,
        message,
        form: None,
        range: None,
    };
    Frame::Refused {
        refused: said.into_iter().map(error).collect(),
    }
}

/// `text`, checked by what `stack` declares.
async fn checked<E: Reader>(stack: &Stack, text: &str, env: &E) -> Result<Checked, Failed> {
    let failed = |error: &dyn std::fmt::Display| Failed::Branch(error.to_string());
    let analyzer = Analyzer::new().map_err(|error| failed(&error))?;
    let analyzer = analyzer.with_policies(policies());
    let checked = check_on(&analyzer, stack, text, env).await;
    checked.map_err(|error| failed(&error))
}
