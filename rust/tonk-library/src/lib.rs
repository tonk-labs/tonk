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
    "router.clj",
    "core.clj",
    "core-elements.clj",
    "issue.clj",
    "tasks.clj",
    "views.clj",
];

/// The documents a profile starts from, in the order they are read.
pub const PROFILE: &[&str] = &[
    "router.clj",
    "profile.clj",
    "profile-views.clj",
    "profile-elements.clj",
];

/// Each document and script of the library, by its path relative to [`ROOT`].
const FILES: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/bundled.rs"));

/// Every relation a document of the library declares, sorted. It is made with
/// [`FILES`], so that a program that asks for these alone holds no file.
const RELATIONS: &[&str] = include!(concat!(env!("OUT_DIR"), "/relations.rs"));

/// When this library was made, in seconds since 1970: the time of the commit it
/// was built from, or of the build while it is worked on. The hash of a library
/// says whether two are the same, and this which of them is later. `None` where
/// the build could not tell.
///
/// Its digits stay in the binary as they are, where the test of an upgrade
/// makes the worker of the same build one that holds an earlier library.
pub fn made() -> Option<u64> {
    let made: &str = include!(concat!(env!("OUT_DIR"), "/made.rs"));
    std::hint::black_box(made)
        .strip_prefix("made:")?
        .parse()
        .ok()
}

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

/// Whether a document tonk ships names `relation`: `xyz.tonk/table` is its
/// own, and what a person declared in a space is not.
pub fn declares(relation: &str) -> bool {
    RELATIONS.binary_search(&relation).is_ok()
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

    /// What the library declares is known by name, and what it only mentions
    /// is not.
    #[dialog_common::test]
    fn it_knows_the_relations_it_declares() {
        for relation in ["xyz.tonk/table", "xyz.tonk/issue", "xyz.tonk.hub/pinned"] {
            assert!(declares(relation), "{relation}");
        }
        for relation in ["", ":the", "table", "my.garden/plant", "xyz.tonk/nothing"] {
            assert!(!declares(relation), "{relation}");
        }
        assert!(RELATIONS.is_sorted());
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

    /// The library as the application serves it: each source is one file,
    /// with the text it has here, so a device that fetches it and one that
    /// has it in its binary install the same library. A first visit then
    /// makes one request for what a profile starts from.
    ///
    /// The script runs where the application is built; what it writes is
    /// what a browser reads.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_is_served_with_each_source_in_one_file() -> anyhow::Result<()> {
        let served = std::env::temp_dir().join(format!("tonk-library-{}", std::process::id()));
        for (path, bytes) in FILES {
            let file = served.join(path);
            std::fs::create_dir_all(file.parent().unwrap())?;
            std::fs::write(file, bytes)?;
        }
        // The sheets of the views are served, and no library names them.
        macro_rules! sheets {
            ($($sheet:literal),*) => {
                [$(($sheet, include_str!(concat!("../../tonk-core/assets/library/", $sheet)))),*]
            };
        }
        let sheets = sheets!["gooey/in-browser/hub.css", "profile-views.css", "views.css"];
        for (sheet, text) in sheets {
            let file = served.join(sheet);
            std::fs::create_dir_all(file.parent().unwrap())?;
            std::fs::write(file, text)?;
        }
        let script = include_str!("../../tonk-ui/scripts/whole-library.sh");
        let mut command = std::process::Command::new("sh");
        let ran = command
            .args(["-c", script, "whole-library.sh"])
            .arg(&served);
        assert!(ran.status()?.success());

        for (path, _) in FILES.iter().filter(|(path, _)| path.ends_with(".clj")) {
            let files = match *path {
                "core.clj" => SPACE,
                "profile.clj" => PROFILE,
                part if [SPACE, PROFILE].concat().contains(&part) => {
                    assert!(!served.join(part).exists(), "{part} is served twice");
                    continue;
                }
                path => &[path],
            };
            let files: Vec<_> = files.iter().filter_map(|file| document(file)).collect();
            let whole = include(&files.join("\n"), &root(), &Bundled).await;
            let written = std::fs::read_to_string(served.join(path))?;
            assert!(written == whole.unwrap().text, "{path}");
        }
        let joined = sheets.map(|(_, text)| text).concat();
        assert!(std::fs::read_to_string(served.join("every-view.css"))? == joined);
        for (sheet, _) in sheets {
            assert!(!served.join(sheet).exists(), "{sheet} is served twice");
        }
        std::fs::remove_dir_all(served)?;
        Ok(())
    }
}
