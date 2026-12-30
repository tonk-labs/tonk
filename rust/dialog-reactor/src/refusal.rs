//! Why a service refused what was asked of it, read out of the error it
//! came back as.

use dialog_capability::access::AuthorizeError;
use dialog_effects::Rejection;
use dialog_repository::PublishError;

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
            use dialog_repository::ResolveError;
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
