//! The standard library, bundled into the binary, and what a document
//! includes.
//!
//! The service worker seeds the library from its served `/library/`
//! directory. A host without that directory (the command line tool, or the
//! worker running natively) seeds from a copy compiled into the binary, so
//! its documents have no place of their own to be relative to. They are given
//! [`ROOT`] instead, and [`Bundled`] serves what they include.
//!
//! A document includes a file by a text that names it, `"@include
//! ./table/connected.js"`: [`include()`] puts the file's text in its place,
//! before the document is checked. What is put in is a value and is never
//! read as notation, so an included file includes nothing in turn.

mod include;

use url::Url;

pub use include::{Included, Load, Missing, include};

/// The directory bundled library documents are located in, against which
/// what they include is resolved.
pub const ROOT: &str = "tonk-library:///";

/// The documents a space starts from, in the order they are read. They are
/// one text: the views draw what the documents before them declare.
pub const SPACE: &[&str] = &[
    "core.clj",
    "core-elements.clj",
    "issue.clj",
    "tasks.clj",
    "views.clj",
];

/// The documents a profile starts from, in the order they are read.
pub const PROFILE: &[&str] = &["profile.clj", "profile-views.clj", "profile-elements.clj"];

/// Each document and script of the library, by its path relative to [`ROOT`].
const FILES: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/bundled.rs"));

/// Every document and script of the library, by its path relative to [`ROOT`]
/// and as written.
pub fn files() -> impl Iterator<Item = (&'static str, &'static str)> {
    let texts = FILES.iter();
    texts.filter_map(|(path, bytes)| Some((*path, std::str::from_utf8(bytes).ok()?)))
}

/// The library's directory as a location.
pub fn root() -> Url {
    Url::parse(ROOT).expect("ROOT is a directory URL")
}

/// The bundled library document at `path`, such as `core.clj`, as written:
/// what it includes is not put in.
pub fn document(path: &str) -> Option<&'static str> {
    let (_, bytes) = FILES.iter().find(|(known, _)| *known == path)?;
    std::str::from_utf8(bytes).ok()
}

/// Serves the library's own files, and nothing else: a reference that
/// resolves outside [`ROOT`] is refused.
#[derive(Debug, Clone, Copy, Default)]
pub struct Bundled;

impl Bundled {
    /// The bundled content at `uri`.
    pub fn get(&self, uri: &Url) -> Option<&'static [u8]> {
        let path = uri.as_str().strip_prefix(ROOT)?;
        let (_, bytes) = FILES.iter().find(|(known, _)| *known == path)?;
        Some(bytes)
    }
}

impl Load for Bundled {
    async fn load(&self, uri: &Url) -> Result<Vec<u8>, String> {
        self.get(uri)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| "it is not a file of the library".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    #[dialog_common::test]
    fn it_serves_only_the_library() {
        let root = root();
        assert!(Bundled.get(&root.join("./core.clj").unwrap()).is_some());
        for reference in ["./missing.js", "/etc/passwd", "file:///core.clj"] {
            let uri = root.join(reference).unwrap();
            assert_eq!(Bundled.get(&uri), None, "{reference}");
        }
    }

    /// Every document of the library finds every file it includes.
    #[dialog_common::test]
    async fn it_puts_in_all_the_library_includes() {
        let mut count = 0;
        for (path, _) in FILES.iter().filter(|(path, _)| path.ends_with(".clj")) {
            let text = document(path).unwrap();
            let included = include(text, &root(), &Bundled).await;
            let included = included.unwrap_or_else(|missing| panic!("{path}: {missing:?}"));
            assert!(!included.text.contains("\"@include "), "{path}");
            count += 1;
        }
        assert!(count > 100, "{count} documents");
    }
}
