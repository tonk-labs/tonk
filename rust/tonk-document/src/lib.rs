//! A document of Dialog notation, run against a branch: what a person typed
//! into a cell, or an agent sent, is checked by what the branch declares,
//! asked, written, and told of.
//!
//! [`Document::check`] reads and checks the text. [`Document::ask`] answers
//! what it asks and writes nothing. [`Document::commit`] writes it whole, in
//! one commit through the branch's stack; [`Document::commit_once`] writes it
//! on the head it was checked on or not at all.

pub mod drawing;
mod facts;
pub mod invoke;
pub mod names;
pub mod paths;
mod policy;
mod preview;
mod report;
mod rows;
mod view;

use std::collections::BTreeSet;
use std::pin::pin;

use dialog_corpus::{Cardinality, Changes, Entity, Fact, Revision, Statement, Update};
use dialog_notation::apply::{Did, DocumentReport, Stage, stage};
use dialog_notation::live::{Live, Reader};
use dialog_notation::store::Read;
use dialog_notation::{
    Analyzer, Checked, Point, Segment, Step, StoredRules, Syntax, Written, answer, check_on,
    check_trees, not_in_force, parse_document,
};
use dialog_query::concept::descriptor::ConceptStatement;
use dialog_repository::{
    Branch, CommitError, Effect, PublishError, Replaced, Retractions, Snapshot, Stack, StackEnv,
};
use futures_util::StreamExt as _;

pub use facts::{Facts, Lack};
pub use policy::policies;
pub use rows::Row as DrawnRow;
pub use tonk_worker_api::{Commits, Match, Place, Range, Row, Said, Sends, Severity};
pub use view::{Ask, Event, Frame, Missing, Ops, View};

/// How often a commit is made again when another writer moved the branch.
const ATTEMPTS: usize = 5;

/// Why a document is not run.
#[derive(Debug, thiserror::Error)]
pub enum Failed {
    /// Something in it is wrong; nothing of it was written. Everything that
    /// is, in the order written, and never empty.
    #[error("{}", .0.iter().map(Said::to_string).collect::<Vec<_>>().join("\n"))]
    Refused(Vec<Said>),
    /// It sends a command the caller lets no document send; nothing of it
    /// was written.
    #[error("the document sends the command {0}")]
    Command(String),
    /// Another writer moved the branch since the document was checked;
    /// nothing of it was written.
    #[error("the branch moved since the document was checked")]
    Moved,
    /// The branch could not be read or written.
    #[error("{0}")]
    Branch(String),
}

impl From<CommitError> for Failed {
    fn from(error: CommitError) -> Failed {
        match error {
            CommitError::Publish(PublishError::VersionMismatch { .. }) => Failed::Moved,
            error => Failed::Branch(error.to_string()),
        }
    }
}

/// What a document is checked and answered by: a branch, or the stack over
/// one.
pub trait Store {
    /// The head it stands at.
    fn head(&self) -> Option<Revision>;
}

impl Store for Branch {
    fn head(&self) -> Option<Revision> {
        self.revision()
    }
}

impl Store for Stack {
    fn head(&self) -> Option<Revision> {
        self.primary().revision()
    }
}

/// A sound document, checked by what a branch declared.
pub struct Document {
    text: String,
    /// Whether `text` only shows it: it was given as a tree.
    sent: bool,
    /// The head it was checked on.
    head: Option<Revision>,
    /// The forms as written.
    forms: Vec<Syntax>,
    /// Where each is in the text.
    written: Written,
    analyzer: Analyzer,
    checked: Checked,
}

/// What a commit made of a document.
pub struct Committed {
    /// The head it left.
    pub revision: Revision,
    /// What performs the commands it landed, where it landed any.
    pub effect: Option<Effect>,
    /// Each form, as the branch stood when the document was applied.
    pub before: Vec<Match>,
    /// Each form, as the document left it.
    pub after: Vec<Match>,
    /// What there is to say of a document that was accepted: its warnings.
    pub said: Vec<Said>,
    /// How much was written.
    pub commits: Commits,
}

/// What a document would leave.
pub struct Preview {
    /// Each form, as the branch stands: what a question answers, and what a
    /// write would take or put another value in place of.
    pub before: Vec<Match>,
    /// Each form, as it would be answered.
    pub blocks: Vec<Match>,
    /// How much it would write.
    pub commits: Commits,
}

/// What in `text` cannot be read, whatever a branch declares. Empty for a
/// text that can be, though its check may still refuse it.
pub fn misread(text: &str) -> Vec<Said> {
    let parsed = parse_document(text);
    let diagnostics = parsed.diagnostics.iter();
    diagnostics
        .map(|diagnostic| report::said(text, &parsed.written, diagnostic))
        .collect()
}

/// `text` with each form blanked that only sends commands, so that the rest
/// stands where it stood, and those forms.
fn apart(text: &str) -> (String, Vec<Syntax>) {
    let parsed = parse_document(text);
    let mut rest = String::with_capacity(text.len());
    let mut sends = Vec::new();
    let starts = std::iter::once(0).chain(text.match_indices('\n').map(|(at, _)| at + 1));
    let starts: Vec<usize> = starts.collect();
    let offset = |point: Point| {
        let line = *starts.get(point.line as usize)?;
        let mut columns = text[line..].char_indices().map(|(at, _)| line + at);
        let past = (point.column as usize == text[line..].chars().count()).then_some(text.len());
        columns.nth(point.column as usize).or(past)
    };
    let mut taken = 0;
    for (at, form) in parsed.trees.iter().enumerate() {
        if !sends_only(form) {
            continue;
        }
        let span = parsed.written.span(&[Segment::Item(at)]);
        let span = span.and_then(|span| Some((offset(span.start)?, offset(span.end)?)));
        // A form that has no place is left for the whole to be checked with.
        let Some((start, end)) = span else {
            continue;
        };
        rest.push_str(&text[taken..start]);
        rest.extend(text[start..end].chars().map(|char| match char {
            '\n' => '\n',
            _ => ' ',
        }));
        taken = end;
        sends.push(form.clone());
    }
    rest.push_str(&text[taken..]);
    (rest, sends)
}

/// Whether `form` sends commands and writes nothing: each relation it asserts
/// ends in `!`.
fn sends_only(form: &Syntax) -> bool {
    let (Some("assert"), Syntax::Application(_, asserted)) = (form.applies(), form) else {
        return false;
    };
    let command = |relation: &Syntax| {
        let relation = relation.to_string();
        relation.starts_with(':') && relation.ends_with('!')
    };
    let sends = |fact: &Syntax| match fact {
        Syntax::Application(_, said) => {
            !said.items.is_empty() && said.items.iter().step_by(2).all(command)
        }
        _ => false,
    };
    !asserted.items.is_empty() && asserted.items.iter().all(sends)
}

/// What a document says: what it writes, and what it sends.
#[derive(Clone)]
pub struct Says {
    /// Each fact it writes, those of its definitions too.
    pub facts: Vec<Fact>,
    /// Each command it sends.
    pub commands: Vec<ConceptStatement>,
}

/// Facts read off a branch, written on another or taken back: those of a
/// definition too, which are the engine's to write and refused as claims.
#[derive(Clone, Debug, Default)]
pub struct Stored(pub Vec<Fact>);

impl Statement for Stored {
    fn assert(self, update: &mut impl Update) {
        for fact in self.0 {
            update.record(fact.the, fact.of, fact.is, Cardinality::Many);
        }
    }

    fn retract(self, update: &mut impl Update) {
        for fact in self.0 {
            update.unrecord(fact.the, fact.of, fact.is);
        }
    }
}

impl Document {
    /// `text`, checked by what `store` declares.
    pub async fn check<'a, S, E>(store: &'a S, text: &str, env: &E) -> Result<Document, Failed>
    where
        S: Store + Read<E>,
        &'a S: Into<StoredRules<'a>>,
        E: Reader,
    {
        let head = store.head();
        let failed = |error: &dyn std::fmt::Display| Failed::Branch(error.to_string());
        let analyzer = Analyzer::new().map_err(|error| failed(&error))?;
        let analyzer = analyzer.with_policies(policies());
        let checked = check_on(&analyzer, store, text, env).await;
        let checked = checked.map_err(|error| failed(&error))?;
        let parsed = parse_document(text);
        let refused: Vec<Said> = checked
            .refusals()
            .map(|refused| report::said(text, &parsed.written, refused))
            .collect();
        if !refused.is_empty() {
            return Err(Failed::Refused(refused));
        }
        Ok(Document {
            text: text.into(),
            sent: false,
            head,
            forms: parsed.trees,
            written: parsed.written,
            analyzer,
            checked,
        })
    }

    /// The command `send`, checked by what `store` declares. It is checked as
    /// the tree it is: what a person typed is a value in it, never text read
    /// again.
    pub async fn send<'a, S, E>(store: &'a S, send: Syntax, env: &E) -> Result<Document, Failed>
    where
        S: Store + Read<E>,
        &'a S: Into<StoredRules<'a>>,
        E: Reader,
    {
        let head = store.head();
        let failed = |error: &dyn std::fmt::Display| Failed::Branch(error.to_string());
        let analyzer = Analyzer::new().map_err(|error| failed(&error))?;
        let mut analyzer = analyzer.with_policies(policies());
        // A check of a tree looks no name up, so the command's concept is
        // read first, off a send of it that says nothing.
        if let Syntax::Application(command, _) = &send {
            let named = check_on(&analyzer, store, &format!("({command} {{}})"), env).await;
            let named = named.map_err(|error| failed(&error))?;
            for taken in named.taken() {
                let claimed = check_on(&analyzer, store, &taken.claim, env).await;
                analyzer.applied(&claimed.map_err(|error| failed(&error))?);
            }
        }
        let checked = check_trees(&analyzer, store, vec![send.clone()], env).await;
        let checked = checked.map_err(|error| failed(&error))?;
        let text = send.to_string();
        let written = Written::default();
        let refusals = checked.refusals();
        let refused: Vec<Said> = refusals
            .map(|refused| report::said(&text, &written, refused))
            .collect();
        if !refused.is_empty() {
            return Err(Failed::Refused(refused));
        }
        Ok(Document {
            text,
            sent: true,
            head,
            forms: vec![send],
            written,
            analyzer,
            checked,
        })
    }

    /// It, checked again by what `store` declares now.
    async fn again<'a, S, E>(&self, store: &'a S, env: &E) -> Result<Document, Failed>
    where
        S: Store + Read<E>,
        &'a S: Into<StoredRules<'a>>,
        E: Reader,
    {
        match (self.sent, self.forms.as_slice()) {
            (true, [send]) => Document::send(store, send.clone(), env).await,
            _ => Document::check(store, &self.text, env).await,
        }
    }

    /// Whether applying it writes anything: it holds more than questions.
    pub fn writes(&self) -> bool {
        (0..self.forms.len()).any(|form| !self.asks(form))
    }

    /// Whether `form` is a question.
    fn asks(&self, form: usize) -> bool {
        let steps = self.checked.steps().iter().zip(self.checked.step_forms());
        let mut steps = steps.filter(|(_, at)| **at == form).peekable();
        steps.peek().is_some()
            && steps.all(|(step, _)| matches!(step, Step::Query(_) | Step::Subscribed(_)))
    }

    /// What it asks, answered from `store` as it stands. A form that would
    /// write has no rows.
    pub async fn ask<S, E>(&self, store: &S, env: &E) -> Vec<Match>
    where
        S: Read<E> + dialog_common::ConditionalSync,
        for<'a> &'a S: Into<Live>,
        E: Reader,
    {
        let mut answers = answer(store, &self.checked, env)
            .await
            .forms
            .into_iter()
            .peekable();
        let names = report::Names::of(&self.checked);
        let forms = self.forms.iter().enumerate();
        forms
            .map(|(at, form)| {
                let answered = answers.next_if(|answer| answer.form == at);
                report::matched(at, form, answered.map(|answer| answer.answered), &names)
            })
            .collect()
    }

    /// [`Self::ask`], with what each form that writes takes from `store`, or
    /// puts another value in place of. Of a form in `told` it is not asked: the
    /// commit tells it ([`report::Stood`]).
    async fn stands<S, E>(&self, store: &S, told: &BTreeSet<usize>, env: &E) -> Vec<Match>
    where
        S: Store + Read<E> + dialog_common::ConditionalSync,
        for<'a> &'a S: Into<StoredRules<'a>> + Into<Live>,
        E: Reader,
    {
        let mut blocks = self.ask(store, env).await;
        let writes = (0..self.forms.len()).filter(|form| !self.asks(*form));
        let writes = writes.filter(|form| !told.contains(form));
        let questions = writes.flat_map(|form| {
            let asked = report::displaces(&self.forms[form]).into_iter();
            asked.map(move |question| (form, question))
        });
        let questions: Vec<(usize, String)> = questions.collect();
        if questions.is_empty() {
            return blocks;
        }
        let whole: Vec<&str> = questions.iter().map(|(_, asked)| &**asked).collect();
        if let Ok(asked) = Document::check(store, &whole.join("\n"), env).await {
            let answers = asked.ask(store, env).await;
            for ((form, _), answer) in questions.iter().zip(answers) {
                blocks[*form].results.extend(answer.results);
            }
            return blocks;
        }
        // One is of a relation the document itself declares, of which the
        // branch holds nothing. The others are asked without it.
        for (form, question) in &questions {
            if let Ok(asked) = Document::check(store, question, env).await {
                let answers = asked.ask(store, env).await.into_iter();
                let rows = answers.flat_map(|answer| answer.results);
                blocks[*form].results.extend(rows);
            }
        }
        blocks
    }

    /// The forms of which the commit tells what they put another value in place
    /// of.
    fn told(&self, report: &DocumentReport) -> BTreeSet<usize> {
        let names = report::Names::of(&self.checked);
        let forms = self.forms.iter().zip(&report.forms).enumerate();
        let told = forms.filter(|(_, (form, did))| report::is_told(form, &did.did, &names));
        told.map(|(form, _)| form).collect()
    }

    /// `before`, with what the commit says stood where the forms in `told`
    /// write.
    fn stood(
        &self,
        before: &mut [Match],
        told: &BTreeSet<usize>,
        report: &DocumentReport,
        replaced: Vec<Replaced>,
    ) {
        let stood = report::Stood::of(replaced);
        let names = report::Names::of(&self.checked);
        for form in told {
            let rows = stood.rows(&self.forms[*form], &report.forms[*form].did, &names);
            before[*form].results.extend(rows);
        }
    }

    /// Each form as it would be answered had the document been applied to
    /// `stack`, and how much it would write. Nothing is written.
    pub async fn preview<E>(&self, stack: &Stack, env: &E) -> Result<Preview, Failed>
    where
        E: Reader + StackEnv,
    {
        let (transaction, report) = self.stage(stack.transaction(), env).await?;
        let pending = preview::Staged::new(transaction, stack);
        let before = self.stands(stack, &BTreeSet::new(), env).await;
        let mut blocks = self.ask(&pending, env).await;
        let names = report::Names::of(&self.checked);
        for form in (0..self.forms.len()).filter(|form| !self.asks(*form)) {
            let did = &report.forms[form].did;
            (_, blocks[form].results) = report::rows(&self.forms[form], did, &names);
        }
        Ok(Preview {
            before,
            blocks,
            commits: report::commits(&report),
        })
    }

    /// What there is to say of it before it is applied.
    pub fn said(&self) -> Vec<Said> {
        let diagnostics = self.checked.diagnostics().iter();
        diagnostics
            // Whether the branch holds a rule that reads a command is not
            // known here, as the check knows the document's rules alone.
            .filter(|diagnostic| diagnostic.unread.is_none())
            .map(|diagnostic| report::said(&self.text, &self.written, diagnostic))
            .collect()
    }

    /// Its writes staged into `transaction`, which the caller commits, and
    /// what they are.
    pub async fn stage<T: Stage + Read<E>, E: Reader>(
        &self,
        transaction: T,
        env: &E,
    ) -> Result<(T, DocumentReport), Failed> {
        let staged = stage(transaction, &self.analyzer, &self.checked, env).await;
        staged.map_err(|error| Failed::Branch(error.to_string()))
    }

    /// Write it through `stack`, in one commit, made again over the head
    /// that won when another writer moved the branch first: checked again
    /// then too, as that writer may have declared something.
    ///
    /// `tick` goes beside the commands it sends, when it sends any.
    /// `forbids` says of a command, by its entity and relation, whether this document may not send it: one
    /// that does is [`Failed::Command`].
    pub async fn commit<E>(
        mut self,
        stack: &Stack,
        tick: Changes,
        forbids: impl Fn(&Entity, &str) -> bool,
        env: &E,
    ) -> Result<Committed, Failed>
    where
        E: Reader + StackEnv,
    {
        let mut attempt = 0;
        loop {
            attempt += 1;
            if stack.head() != self.head {
                self = self.again(stack, env).await?;
            }
            let retractions = Retractions::new();
            let (mut transaction, mut report) = self.stage(stack.transaction(), env).await?;
            if let Some((_, sent)) = report::sent(&report).find(|(this, sent)| forbids(this, sent))
            {
                return Err(Failed::Command(sent.to_string()));
            }
            if report::sent(&report).next().is_some() {
                transaction = transaction.assert(tick.clone());
            }
            let told = self.told(&report);
            let mut before = self.stands(stack, &told, env).await;
            let publish = transaction.tell(&retractions).commit().publish();
            let landed = match publish.perform(env).await.map_err(Failed::from) {
                Err(Failed::Moved) if attempt < ATTEMPTS => {
                    let refreshed = stack.primary().refresh(env).await;
                    refreshed.map_err(|error| Failed::Branch(error.to_string()))?;
                    continue;
                }
                landed => landed?,
            };
            report.told(retractions.take());
            self.stood(&mut before, &told, &report, retractions.take_replaced());
            let effect = Some(landed.effect()).filter(|effect| !effect.is_empty());
            let landed = (landed.revision().clone(), effect);
            return Ok(self.committed(stack, before, landed, report, env).await);
        }
    }

    /// Write it on `branch`, a handle nothing else refreshes, at the head it
    /// was checked on: [`Failed::Moved`] where another writer moved that. It
    /// goes outside the branch's stack and so may send no command, which is
    /// [`Failed::Command`].
    pub async fn commit_once<E>(self, branch: &Branch, env: &E) -> Result<Committed, Failed>
    where
        E: Reader + StackEnv,
    {
        if branch.head() != self.head {
            return Err(Failed::Moved);
        }
        let retractions = Retractions::new();
        let (transaction, mut report) = self.stage(branch.transaction(), env).await?;
        if let Some((_, sent)) = report::sent(&report).next() {
            return Err(Failed::Command(sent.to_string()));
        }
        let told = self.told(&report);
        let mut before = self.stands(branch, &told, env).await;
        // Published apart: one that loses to another writer fails, and is
        // not built again.
        let batch = transaction.tell(&retractions).commit().perform(env);
        let landed = (batch.await?.publish().perform(env).await?, None);
        report.told(retractions.take());
        self.stood(&mut before, &told, &report, retractions.take_replaced());
        Ok(self.committed(branch, before, landed, report, env).await)
    }

    /// [`says`](Self::says) of `text`, read off `store`, checked once and not
    /// twice where its commands are forms of their own, as a library's are:
    /// the rest is checked without them, and they are checked by what it
    /// declares.
    pub async fn read<E>(store: &Branch, text: &str, env: &E) -> Result<Says, Failed>
    where
        E: Reader + StackEnv,
    {
        let (rest, sends) = apart(text);
        if sends.is_empty() {
            return Document::check(store, text, env)
                .await?
                .says(store, env)
                .await;
        }
        // What is refused of either is told of the whole text.
        if let Ok(rest) = Document::check(store, &rest, env).await {
            let mut analyzer = rest.analyzer.clone();
            analyzer.applied(&rest.checked);
            let sent = check_trees(&analyzer, store, sends, env).await;
            let sent = sent.map_err(|error| Failed::Branch(error.to_string()))?;
            let commands = sent.steps().iter().map(|step| match step {
                Step::Issue(command) => Some(command.clone()),
                _ => None,
            });
            let commands: Option<Vec<_>> = commands.collect();
            if let (None, Some(commands)) = (sent.refusals().next(), commands) {
                let mut says = rest.says(store, env).await?;
                says.commands.extend(commands);
                return Ok(says);
            }
        }
        let whole = Document::check(store, text, env).await?;
        whole.says(store, env).await
    }

    /// What it says, whatever another branch holds already: read off a
    /// commit on `empty`, the branch it was checked on, which holds nothing
    /// and to which nothing is published.
    pub async fn says<E>(mut self, empty: &Branch, env: &E) -> Result<Says, Failed>
    where
        E: Reader + StackEnv,
    {
        let failed = |error: &dyn std::fmt::Display| Failed::Branch(error.to_string());
        let mut commands = Vec::new();
        let mut sending = BTreeSet::new();
        for (step, form) in self.checked.steps().iter().zip(self.checked.step_forms()) {
            if let Step::Issue(command) = step {
                commands.push(command.clone());
                sending.insert(*form);
            }
        }
        // What a command comes to depends on the branch it is sent to, so
        // none is sent here.
        if !sending.is_empty() {
            let forms = self.forms.iter().enumerate();
            let kept = forms.filter(|(form, _)| !sending.contains(form));
            let kept = kept.map(|(_, form)| form.clone()).collect();
            let checked = check_trees(&self.analyzer, empty, kept, env).await;
            self.checked = checked.map_err(|error| failed(&error))?;
        }
        let (transaction, _) = self.stage(empty.transaction(), env).await?;
        let batch = transaction.commit().perform(env).await?;
        let staged = Snapshot::new(empty.subject(), batch.revision());
        let staged = staged.map_err(|error| failed(&error))?;
        let history = staged.history(env);
        let mut records = pin!(history.select(batch.version()));
        let mut facts = Vec::new();
        while let Some(record) = records.next().await {
            let (_, record) = record.map_err(|error| failed(&error))?;
            if record.is_assertion() {
                let claim = record.claim().clone();
                facts.push(Fact {
                    the: claim.the,
                    of: claim.of,
                    is: claim.is,
                });
            }
        }
        Ok(Says { facts, commands })
    }

    async fn committed<S, E>(
        &self,
        store: &S,
        mut before: Vec<Match>,
        (revision, effect): (Revision, Option<Effect>),
        report: DocumentReport,
        env: &E,
    ) -> Committed
    where
        S: Read<E> + dialog_common::ConditionalSync,
        for<'a> &'a S: Into<Live>,
        E: Reader,
    {
        let mut after = self.ask(store, env).await;
        let names = report::Names::of(&self.checked);
        for form in (0..self.forms.len()).filter(|form| !self.asks(*form)) {
            let did = &report.forms[form].did;
            let (was, is) = report::rows(&self.forms[form], did, &names);
            // A document that moved nothing wrote what was there already.
            let kept = self.head.as_ref() == Some(&revision);
            // What was retracted is told by the commit, which knows.
            if kept {
                before[form].results = is.clone();
            } else if !did.iter().any(|did| matches!(did, Did::Asserted(_))) || !was.is_empty() {
                before[form].results = was;
            }
            after[form].results = is;
        }
        // The document is on the branch: what cannot be read now is not
        // said, and refuses nothing.
        let shadowed = not_in_force(store, &self.checked, &report, env).await;
        let shadowed = shadowed.unwrap_or_default();
        let mut said = self.said();
        said.extend(
            (report.diagnostics.iter().chain(&shadowed))
                .map(|diagnostic| report::said(&self.text, &self.written, diagnostic)),
        );
        said.extend(report::untaken(&self.text, &self.written, &report));
        said.sort_by_key(|said| said.form);
        Committed {
            commits: report::commits(&report),
            revision,
            effect,
            before,
            after,
            said,
        }
    }
}

#[cfg(test)]
mod tests;
