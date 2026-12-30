//! Bundle the standard library into the binary.
//!
//! Hosts without the served `/library/` directory (the command line tool,
//! the hosted writer, and the worker when it runs natively) seed from copies
//! compiled in: the binary runs where the source tree does not exist. What
//! is bundled is every text of the library, its documents and the scripts
//! they include. The media beside them are not.
//!
//! The output is `bundled.rs`: `(path, bytes)` pairs keyed by the path
//! relative to the library directory, read by `src/lib.rs`; and
//! `relations.rs`: the relations the documents declare, sorted. The worker in
//! a browser asks for those alone, and then holds none of the files.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The library directory, relative to this crate.
const LIBRARY: &str = "../tonk-core/assets/library";

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let directory = manifest
        .join(LIBRARY)
        .canonicalize()
        .expect("the library directory exists");
    let mut files = Vec::new();
    collect(&directory, &mut files);
    files.sort();

    let mut entries = String::new();
    let mut relations = BTreeSet::new();
    for path in files {
        let text = std::fs::read_to_string(&path).expect("a library file is text");
        let mut words = text.split_ascii_whitespace();
        while words.any(|word| word == ":the") {
            if let Some(word) = words.next() {
                relations.insert(word.trim_end_matches(')').to_owned());
            }
        }

        let relative = path.strip_prefix(&directory).expect("inside the library");
        let relative: Vec<_> = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect();
        entries.push_str(&format!(
            "    ({:?}, include_bytes!({:?})),\n",
            relative.join("/"),
            path.display().to_string()
        ));
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("set by cargo"));
    std::fs::write(out.join("bundled.rs"), format!("&[\n{entries}]\n"))
        .expect("OUT_DIR is writable");
    let relations: Vec<_> = relations.into_iter().collect();
    std::fs::write(out.join("relations.rs"), format!("&{relations:?}\n"))
        .expect("OUT_DIR is writable");
}

/// The documents and scripts in `directory` and below it. A new or removed
/// file changes what is bundled, so each directory is watched.
fn collect(directory: &Path, files: &mut Vec<PathBuf>) {
    println!("cargo:rerun-if-changed={}", directory.display());
    for entry in std::fs::read_dir(directory).expect("a library directory is readable") {
        let path = entry.expect("a readable entry").path();
        if path.is_dir() {
            collect(&path, files);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "clj" || extension == "js")
        {
            files.push(path);
        }
    }
}
