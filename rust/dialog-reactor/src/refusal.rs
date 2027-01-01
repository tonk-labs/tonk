//! Why a service refused what was asked of it, read out of the error it
//! came back as.

use dialog_capability::access::AuthorizeError;
use dialog_effects::Rejection;
use dialog_repository::{PublishError, ResolveError};

/// What of a later release stands in the way, if that is what failed: a head
/// it wrote is in a format this one doesn't read, and only an update of the
/// app gets past it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Newer {
    /// The head is at a later format level.
    Level {
        /// The level it is at.
        level: u64,
        /// The highest one this release reads.
        reads_up_to: u64,
    },
    /// The head has a field that has to be understood, and isn't.
    Field {
        /// The field.
        code: u64,
    },
}

impl Newer {
    /// What `error` came of, read out of its chain.
    pub fn of(error: &(dyn std::error::Error + 'static)) -> Option<Self> {
        use dialog_corpus::DialogCorpusError;
        let mut current = Some(error);
        while let Some(node) = current {
            match node.downcast_ref() {
                Some(&DialogCorpusError::NewerFormat { level, reads_up_to }) => {
                    return Some(Self::Level { level, reads_up_to });
                }
                Some(&DialogCorpusError::UnknownField { code }) => {
                    return Some(Self::Field { code });
                }
                _ => {}
            }
            match node.downcast_ref() {
                Some(&ResolveError::NewerFormat { level, reads_up_to }) => {
                    return Some(Self::Level { level, reads_up_to });
                }
                Some(&ResolveError::UnknownField { code }) => return Some(Self::Field { code }),
                _ => {}
            }
            current = node.source();
        }
        None
    }

    /// The error a branch answers with for it.
    pub(crate) fn error(self, branch: &dialog_repository::Branch) -> crate::ReactorError {
        crate::ReactorError::NewerFormat {
            repo: branch.of().to_string(),
            branch: branch.name().to_string(),
            source: match self {
                Self::Level { level, reads_up_to } => {
                    ResolveError::NewerFormat { level, reads_up_to }
                }
                Self::Field { code } => ResolveError::UnknownField { code },
            },
        }
    }
}

/// Walk an error's `source()` chain and probe each node for the typed
/// reason it carries.
///
/// Dialog's effect errors keep their reasons intact — an
/// [`AuthorizeError`] or [`Rejection`] built at the service boundary
/// rides the chain to the caller — but the carrier variants are
/// `#[error(transparent)]`, which forwards `source()` PAST the reason,
/// so a plain downcast walk never lands on it. Each node is therefore
/// probed for the known carrier enums and the reason read out of the
/// variant directly.
macro_rules! chain_reason {
    ($(#[$said:meta])* $name:ident, $reason:ty, $variant:ident) => {
        $(#[$said])*
        pub fn $name<'a>(
            error: &'a (dyn std::error::Error + 'static),
        ) -> Option<&'a $reason> {
            use dialog_corpus::DialogCorpusError;
            use dialog_effects::archive::ArchiveError;
            use dialog_effects::blob::BlobError;
            use dialog_effects::memory::MemoryError;
            use dialog_repository::{CommitError, ResolveError};
            let mut current: Option<&'a (dyn std::error::Error + 'static)> = Some(error);
            while let Some(node) = current {
                if let Some(reason) = node.downcast_ref::<$reason>() {
                    return Some(reason);
                }
                if let Some(PublishError::$variant(reason)) = node.downcast_ref::<PublishError>() {
                    return Some(reason);
                }
                if let Some(ResolveError::$variant(reason)) = node.downcast_ref::<ResolveError>() {
                    return Some(reason);
                }
                if let Some(MemoryError::$variant(reason)) = node.downcast_ref::<MemoryError>() {
                    return Some(reason);
                }
                if let Some(ArchiveError::$variant(reason)) = node.downcast_ref::<ArchiveError>() {
                    return Some(reason);
                }
                if let Some(BlobError::$variant(reason)) = node.downcast_ref::<BlobError>() {
                    return Some(reason);
                }
                if let Some(DialogCorpusError::$variant(reason)) =
                    node.downcast_ref::<DialogCorpusError>()
                {
                    return Some(reason);
                }
                if let Some(CommitError::Fact(DialogCorpusError::$variant(reason))) =
                    node.downcast_ref::<CommitError>()
                {
                    return Some(reason);
                }
                current = node.source();
            }
            None
        }
    };
}

chain_reason!(
    /// Why the service would not authorize it, if that is what failed.
    authorization_reason,
    AuthorizeError,
    Authorization
);
chain_reason!(
    /// Why the service would not take it, if that is what failed.
    rejection_reason,
    Rejection,
    Rejected
);
