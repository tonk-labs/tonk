//! The build id: the crate version plus the source revision of the build.

/// The build id of this binary, such as `0.1.0+1a2b3c4`, or
/// `0.1.0+1a2b3c4-dirty.9f8e7d6` for a source tree with uncommitted changes.
/// `build.rs` generates it.
pub const BUILD_ID: &str = env!("SAPLING_BUILD_ID");

#[cfg(test)]
#[path = "../build/format.rs"]
mod format;

#[cfg(test)]
#[path = "../build/revision.rs"]
mod revision;
