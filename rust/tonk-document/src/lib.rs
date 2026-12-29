//! A document of Dialog notation, run against a branch: what a person typed
//! into a cell, or an agent sent, is checked by what the branch declares,
//! asked, written, and told of.
//!
//! [`Document::check`] reads and checks the text. [`Document::ask`] answers
//! what it asks and writes nothing. [`Document::commit`] writes it whole, in
//! one commit through the branch's stack.

mod preview;
mod report;

use dialog_corpus::{Changes, Revision};
use dialog_notation::apply::{DocumentReport, Stage, stage};
use dialog_notation::live::{Live, Reader};
use dialog_notation::store::Read;
use dialog_notation::{
    Analyzer, Checked, StoredRules, Syntax, Written, answer, check_on, not_in_force, parse_document,
};
use dialog_query::concept::descriptor::ConceptStatement;
use dialog_repository::{
    CommitError, InvocationReport, PublishError, Retractions, Stack, StackEnv,
};

pub use report::{Block, Commits, Place, Range, Row, Said, Severity};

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
    /// The branch could not be read or written.
    #[error("{0}")]
    Branch(String),
}

/// A sound document, checked by what a branch declared.
pub struct Document {
    text: String,
    /// The forms as written.
    forms: Vec<Syntax>,
    /// Where each is in the text.
    written: Written,
    analyzer: Analyzer,
    checked: Checked,
}

/// What a commit made of a document.
pub struct Committed {
    /// What the publish did: the head it left, and the commands it landed.
    pub report: InvocationReport,
    /// Each form, as the branch stood when the document was applied.
    pub before: Vec<Block>,
    /// Each form, as the document left it.
    pub after: Vec<Block>,
    /// What there is to say of a document that was accepted: its warnings.
    pub said: Vec<Said>,
    /// How much was written.
    pub commits: Commits,
}

/// What a document would leave.
pub struct Preview {
    /// Each form, as it would be answered.
    pub blocks: Vec<Block>,
    /// How much it would write.
    pub commits: Commits,
}

impl Document {
    /// `text`, checked by what `store` declares.
    pub async fn check<'a, S, E>(store: &'a S, text: &str, env: &E) -> Result<Document, Failed>
    where
        S: Read<E>,
        &'a S: Into<StoredRules<'a>>,
        E: Reader,
    {
        let failed = |error: &dyn std::fmt::Display| Failed::Branch(error.to_string());
        let analyzer = Analyzer::new().map_err(|error| failed(&error))?;
        let analyzer = analyzer.with_policies(dialog_html::policies());
        let checked = check_on(&analyzer, store, text, env).await;
        let checked = checked.map_err(|error| failed(&error))?;
        let parsed = parse_document(text);
        let refused: Vec<Said> = checked
            .refusals()
            .map(|refused| Said::of(text, &parsed.written, refused))
            .collect();
        if !refused.is_empty() {
            return Err(Failed::Refused(refused));
        }
        Ok(Document {
            text: text.into(),
            forms: parsed.trees,
            written: parsed.written,
            analyzer,
            checked,
        })
    }

    /// Whether applying it writes anything: it holds more than questions.
    pub fn writes(&self) -> bool {
        (0..self.forms.len()).any(|form| !self.asks(form))
    }

    /// Whether `form` is a question.
    fn asks(&self, form: usize) -> bool {
        use dialog_notation::Step;
        let steps = self.checked.steps().iter().zip(self.checked.step_forms());
        let mut steps = steps.filter(|(_, at)| **at == form).peekable();
        steps.peek().is_some()
            && steps.all(|(step, _)| matches!(step, Step::Query(_) | Step::Subscribed(_)))
    }

    /// What it asks, answered from `store` as it stands. A form that would
    /// write has no rows.
    pub async fn ask<S, E>(&self, store: &S, env: &E) -> Vec<Block>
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
        let forms = self.forms.iter().enumerate();
        forms
            .map(|(at, form)| {
                let answered = answers.next_if(|answer| answer.form == at);
                Block::of(at, form, answered.map(|answer| answer.answered))
            })
            .collect()
    }

    /// Each form as it would be answered had the document been applied to
    /// `stack`, and how much it would write. Nothing is written.
    pub async fn preview<E>(&self, stack: &Stack, env: &E) -> Result<Preview, Failed>
    where
        E: Reader + StackEnv,
    {
        let (transaction, report) = self.stage(stack.transaction(), env).await?;
        let pending = preview::Staged::new(transaction, stack);
        let mut blocks = self.ask(&pending, env).await;
        for form in (0..self.forms.len()).filter(|form| !self.asks(*form)) {
            let did = &report.forms[form].did;
            (_, blocks[form].results) = report::rows(&self.forms[form], did);
        }
        Ok(Preview {
            blocks,
            commits: Commits::of(&report),
        })
    }

    /// What there is to say of it before it is applied.
    pub fn said(&self) -> Vec<Said> {
        let diagnostics = self.checked.diagnostics().iter();
        diagnostics
            // Whether the branch holds a rule that reads a command is not
            // known here, as the check knows the document's rules alone.
            .filter(|diagnostic| diagnostic.unread.is_none())
            .map(|diagnostic| Said::of(&self.text, &self.written, diagnostic))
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
    /// `forbids` says of a command's relation whether no document may send
    /// it: one that does is [`Failed::Command`].
    pub async fn commit<E>(
        mut self,
        stack: &Stack,
        tick: Changes,
        forbids: impl Fn(&str) -> bool,
        env: &E,
    ) -> Result<Committed, Failed>
    where
        E: Reader + StackEnv,
    {
        let failed = |error: CommitError| Failed::Branch(error.to_string());
        for attempt in 1.. {
            let head = revision(stack);
            let before = self.ask(stack, env).await;
            let retractions = Retractions::new();
            let (mut transaction, mut report) = self.stage(stack.transaction(), env).await?;
            let sent: Vec<&ConceptStatement> = report::sent(&report).collect();
            if let Some(sent) = report::relations(&sent).find(|sent| forbids(sent)) {
                return Err(Failed::Command(sent));
            }
            if !sent.is_empty() {
                transaction = transaction.assert(tick.clone());
            }
            transaction = transaction.tell(&retractions);
            let landed = transaction.commit().publish().perform(env).await;
            let landed = match landed {
                Err(CommitError::Publish(PublishError::VersionMismatch { .. }))
                    if attempt < ATTEMPTS =>
                {
                    let refreshed = stack.primary().refresh(env).await;
                    refreshed.map_err(|error| Failed::Branch(error.to_string()))?;
                    self = Document::check(stack, &self.text, env).await?;
                    continue;
                }
                landed => landed.map_err(failed)?,
            };
            report.told(retractions.take());
            return Ok(self
                .committed(stack, (head, before), landed, report, env)
                .await);
        }
        unreachable!("the last attempt returns")
    }

    async fn committed<E: Reader>(
        &self,
        stack: &Stack,
        (head, mut before): (Option<Revision>, Vec<Block>),
        landed: InvocationReport,
        report: DocumentReport,
        env: &E,
    ) -> Committed {
        let mut after = self.ask(stack, env).await;
        for form in (0..self.forms.len()).filter(|form| !self.asks(*form)) {
            let did = &report.forms[form].did;
            let (was, is) = report::rows(&self.forms[form], did);
            // A document that moved nothing wrote what was there already.
            let kept = head.as_ref() == Some(landed.revision());
            before[form].results = if kept { is.clone() } else { was };
            after[form].results = is;
        }
        // The document is on the branch: what cannot be read now is not
        // said, and refuses nothing.
        let shadowed = not_in_force(stack, &self.checked, &report, env).await;
        let shadowed = shadowed.unwrap_or_default();
        let mut said = self.said();
        said.extend(
            (report.diagnostics.iter().chain(&shadowed))
                .map(|diagnostic| Said::of(&self.text, &self.written, diagnostic)),
        );
        said.extend(report::untaken(&self.text, &self.written, &report));
        said.sort_by_key(|said| said.form);
        Committed {
            commits: Commits::of(&report),
            report: landed,
            before,
            after,
            said,
        }
    }
}

/// The head a document would be applied on.
pub fn revision(stack: &Stack) -> Option<Revision> {
    stack.primary().revision()
}

#[cfg(test)]
mod tests;
