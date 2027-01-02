//! A branch as a document staged on it would leave it.

use dialog_capability::Pending;
use dialog_common::ConditionalSend;
use dialog_notation::live::{Live, Reader};
use dialog_notation::store::{Read, Rows};
use dialog_query::attribute::query::all::AttributeQueryAll;
use dialog_query::{Application, DeductiveRule, EvaluationError};
use dialog_repository::{Branch, Stack, StackTransaction};

/// What a transaction staged, read as if it had been committed.
pub(crate) struct Staged<'a> {
    transaction: StackTransaction<&'a Branch>,
    stack: &'a Stack,
}

impl<'a> Staged<'a> {
    pub fn new(transaction: StackTransaction<&'a Branch>, stack: &'a Stack) -> Self {
        Staged { transaction, stack }
    }
}

/// What follows a branch follows the one the transaction is of.
impl From<&Staged<'_>> for Live {
    fn from(staged: &Staged<'_>) -> Live {
        staged.stack.into()
    }
}

impl<E: Reader> Read<E> for Staged<'_> {
    fn read<'a, Q>(
        &'a self,
        query: Q,
        rules: &'a [DeductiveRule],
        env: &'a E,
    ) -> Pending<'a, Result<Rows<Q::Conclusion>, EvaluationError>>
    where
        Q: Application + ConditionalSend + 'a,
        Q::Conclusion: ConditionalSend,
    {
        self.transaction.read(query, rules, env)
    }

    fn begin<'a>(&'a self, query: AttributeQueryAll, env: &'a E) -> Pending<'a, ()> {
        self.transaction.begin(query, env)
    }
}
