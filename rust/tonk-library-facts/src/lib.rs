//! What the documents of the standard library say, read when the app is built.
//!
//! Reading the profile's library takes a browser over two seconds, and a new
//! person waits for it before their first page. It says the same on every
//! device, so the build reads it, with the Dialog the app is built with, and
//! the app writes what was read.
//!
//! Which documents are made is in `src/make.rs`: what a profile and a space
//! start from, and the components that take longest to read.
//!
//! What is made is known by the version of the text it was read from. A text
//! that is any other, of an earlier release or edited while the app runs, has
//! none here and is read as it always was.

mod rows;

use tonk_document::Says;

/// What a document of the library says.
pub struct Made {
    /// The name its install is recorded under, `/library/core.clj`.
    pub source: &'static str,
    /// The version of its text.
    pub version: &'static str,
    facts: &'static [u8],
}

const MADE: &[Made] = include!(concat!(env!("OUT_DIR"), "/made.rs"));

/// Every document that is made, with its facts.
pub fn made() -> impl Iterator<Item = &'static Made> {
    MADE.iter()
}

/// What was made of `source`.
pub fn of(source: &str) -> Option<&'static Made> {
    made().find(|made| made.source == source)
}

/// What the text of `version` says, where it is one the app ships.
pub fn says(version: &str) -> Option<Says> {
    made().find(|made| made.version == version)?.says()
}

impl Made {
    /// What it says. It is the build's own, so it always reads; if it did
    /// not, the text would be read in its place.
    pub fn says(&self) -> Option<Says> {
        rows::read(self.facts).ok()
    }
}

#[cfg(test)]
mod make;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    /// Each document says here, natively and in a browser, what the build
    /// read off it, fact by fact and in the same order.
    #[dialog_common::test]
    async fn what_is_made_is_what_the_text_says() {
        let read = make::make().await;
        assert_eq!(read.len(), MADE.len());
        for ((source, version, says), made) in read.iter().zip(MADE) {
            assert_eq!((&**source, &**version), (made.source, made.version));
            let stored = made.says().unwrap();
            assert!(!stored.facts.is_empty(), "{source}");
            assert_eq!(stored.facts.len(), says.facts.len(), "{source}");
            for (stored, said) in stored.facts.iter().zip(&says.facts) {
                assert_eq!(stored, said, "{source}");
                assert_eq!(stored.is.data_type(), said.is.data_type(), "{source}");
                assert_eq!(stored.is.to_bytes(), said.is.to_bytes(), "{source}");
            }
            assert_eq!(stored.commands, says.commands, "{source}");
            assert!(rows::write(says) == made.facts, "{source}");
        }
        assert!(
            !of("/library/core.clj")
                .unwrap()
                .says()
                .unwrap()
                .commands
                .is_empty()
        );
        assert!(says("seed:of another text").is_none());
    }
}
