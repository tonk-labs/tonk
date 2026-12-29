//! A view kept for a page that draws it.
//!
//! A page asks for one by the model, the view's name and the entity
//! ([`Ask`]). [`View::step`] says what the page does next: the operations
//! that draw it, those of each later change, or that it cannot be drawn and
//! why. The page's `applier.js` (`dialog_html::wire`) applies them.
//!
//! An event the page sends back is the command its element was given, built
//! from the row as it stands ([`View::command`]). A page that has not applied
//! every operation is refused: it showed the person something else.

use std::sync::atomic::{AtomicU64, Ordering};

use dialog_corpus::{Entity, Relation, Value};
use dialog_html::wire::{WireHost, WireOp};
use dialog_html::{Fired, HtmlMount};
use dialog_notation::live::{Live, Reader};
use dialog_notation::view::leveled::Leveled;
use dialog_notation::view::mount::Mount;
use dialog_notation::view::places::Places;
use dialog_notation::view::shape::{Subscription, is_view};
use dialog_notation::{Analyzer, Checked, Step, Syntax, check_on};
use dialog_repository::Stack;
use serde::Serialize;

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
}

impl Ask {
    /// The relation of its model and of the view, `xyz.tonk.account.name` with
    /// `.view/ui`. `None` where they can be the names of none.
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
        let view = format!("{domain}.{name}.view/{view}");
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
}

/// A view as the engine maintains it, and as the page holds it.
struct Drawn {
    leveled: Leveled,
    mount: Mount,
    html: HtmlMount<WireHost>,
    nonce: u64,
    /// How many operations were made of it.
    made: usize,
}

impl Drawn {
    fn new(stack: &Stack, subscription: &Subscription) -> Result<Drawn, String> {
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
        })
    }

    /// The operations of what changed since the last step.
    async fn step<E: Reader>(&mut self, env: &E) -> Result<Vec<WireOp>, String> {
        let frame = self.leveled.poll(env).await.map_err(|e| e.to_string())?;
        let edits = self.mount.apply(frame).map_err(|e| e.to_string())?;
        self.html.apply(&edits).map_err(|e| e.to_string())?;
        Ok(self.html.host_mut().take())
    }

    /// `ops` as the next of it; none where nothing changed.
    fn made(&mut self, ops: Vec<WireOp>) -> Option<Ops> {
        let from = self.made;
        self.made += ops.len();
        (!ops.is_empty()).then_some(Ops {
            nonce: self.nonce,
            from,
            ops,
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

/// A view kept for one page.
pub struct View {
    stack: Stack,
    ask: Ask,
    state: State,
}

impl View {
    /// What `ask` asks for, of the branch `stack` is over. Nothing is read.
    pub fn new(stack: Stack, ask: Ask) -> View {
        View {
            stack,
            ask,
            state: State::New,
        }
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
            match find(&self.stack, &self.ask, env).await? {
                Err(frame) => {
                    if matches!(&self.state, State::Undrawn(told) if *told == frame) {
                        return Ok(None);
                    }
                    self.state = State::Undrawn(frame.clone());
                    return Ok(Some(frame));
                }
                Ok(found) => match &self.state {
                    State::Kept(held, _) if **held == found => {}
                    _ => self.state = State::Kept(Box::new(found), None),
                },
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
        let mut drawn = Drawn::new(&self.stack, subscription).map_err(Failed::Branch)?;
        let ops = drawn.step(env).await.map_err(Failed::Branch)?;
        let ops = drawn.made(ops);
        *kept = Some(Box::new(drawn));
        Ok(ops.map(Frame::Ops))
    }

    /// How many operations were made of the drawing that stands, and its
    /// name.
    pub fn stands(&self) -> Option<(u64, usize)> {
        match &self.state {
            State::Kept(_, Some(drawn)) => Some((drawn.nonce, drawn.made)),
            _ => None,
        }
    }

    /// The command that `fired` sends, from a page that applied `after`
    /// operations of the drawing `nonce`; or why it sends none.
    pub fn command(&self, nonce: u64, after: usize, fired: &Fired) -> Result<Syntax, String> {
        let State::Kept(_, Some(drawn)) = &self.state else {
            return Err("the view is not drawn".into());
        };
        if (nonce, after) != (drawn.nonce, drawn.made) {
            return Err("the page showed something else than what is there now".into());
        }
        let command = drawn.html.fired(fired).map_err(|error| error.to_string())?;
        command.send().map_err(|error| error.to_string())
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

/// The view `ask` asks for, as `stack` holds it now; or what the page is told
/// instead.
async fn find<E: Reader>(
    stack: &Stack,
    ask: &Ask,
    env: &E,
) -> Result<Result<Subscription, Frame>, Failed> {
    let absent = |absent| Ok(Err(Frame::Absent { absent }));
    let Some((model, view)) = ask.relations() else {
        return absent(Missing::Model);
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
            Ok(_) => Ok(found),
            Err(error) => Err(Frame::Refused {
                refused: vec![Said {
                    severity: Severity::Error,
                    message: error.to_string(),
                    form: None,
                    range: None,
                }],
            }),
        });
    }
    let declared = names::declares(stack, &model, env).await;
    absent(match declared.map_err(|e| Failed::Branch(e.to_string()))? {
        true => Missing::View,
        false => Missing::Model,
    })
}

/// `text`, checked by what `stack` declares.
async fn checked<E: Reader>(stack: &Stack, text: &str, env: &E) -> Result<Checked, Failed> {
    let failed = |error: &dyn std::fmt::Display| Failed::Branch(error.to_string());
    let analyzer = Analyzer::new().map_err(|error| failed(&error))?;
    let analyzer = analyzer.with_policies(policies());
    let checked = check_on(&analyzer, stack, text, env).await;
    checked.map_err(|error| failed(&error))
}
