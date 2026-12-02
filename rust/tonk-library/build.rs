//! Bundle the files the standard library includes.
//!
//! Hosts without the served `/library/` directory — the CLI, and the
//! worker when it runs natively — seed library documents from copies
//! compiled into the binary, so whatever those documents `!include` has
//! to be compiled in too: the binary runs where the source tree does not
//! exist (a shipped CLI, a test archive). Every library document is
//! parsed with the notation's own parser and each include is resolved
//! exactly as seeding resolves it, so the set embedded here is the set
//! seeding asks for. Only included files are embedded, and the documents
//! in the library's subdirectories (`language/<id>.yaml`): a component
//! there is installed by its path, and hosts embed the top-level
//! documents themselves. The megabytes of media beside them are not.
//!
//! Includes resolve against the library directory, whichever document
//! they are written in, because that is where seeding parses every
//! library document (see `tonk-worker`'s `router/library.rs`).
//!
//! The output is `bundled.rs`: `(path, bytes)` pairs keyed by the path
//! relative to the library directory, read by `src/lib.rs`.
//!
//! Beside it, `documents.rs` holds the top-level library documents
//! themselves, YAML and notation (`.clj`) alike, keyed by file name: the
//! documents a host without the served directory seeds and installs
//! from. They are kept apart from what documents include, so an include
//! still reaches only an included file.

use std::path::{Path, PathBuf};

use tonk_notation::{Field, FieldValue, Url, parse_at};

/// The library directory, relative to this crate.
const LIBRARY: &str = "../tonk-core/assets/library";

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let directory = manifest
        .join(LIBRARY)
        .canonicalize()
        .expect("the library directory exists");
    // A new or removed document changes what is bundled.
    println!("cargo:rerun-if-changed={}", directory.display());
    let root = Url::from_directory_path(&directory).expect("an absolute path");

    let mut documents = yaml_in(&directory);
    let mut nested = Vec::new();
    for entry in std::fs::read_dir(&directory).expect("the library directory is readable") {
        let path = entry.expect("a readable entry").path();
        if path.is_dir() {
            println!("cargo:rerun-if-changed={}", path.display());
            nested.extend(yaml_in(&path));
        }
    }
    nested.sort();
    documents.extend(nested.iter().cloned());

    let mut bundled: Vec<(String, PathBuf)> = Vec::new();
    for document in &nested {
        let relative = Url::from_file_path(document)
            .expect("an absolute path")
            .as_str()
            .strip_prefix(root.as_str())
            .expect("inside the library directory")
            .to_owned();
        bundled.push((relative, document.clone()));
    }
    for document in documents {
        println!("cargo:rerun-if-changed={}", document.display());
        let text = std::fs::read_to_string(&document).expect("a library document is readable");
        let location = root.clone();
        let name = document
            .strip_prefix(&directory)
            .unwrap_or(&document)
            .to_string_lossy()
            .into_owned();
        let Some(syntax) = parse_at(location.clone(), &text).syntax else {
            continue;
        };
        let mut references = Vec::new();
        for expression in &syntax.expressions {
            collect(&expression.application().fields, &mut references);
        }
        for reference in references {
            let resolved = location.join(&reference).unwrap_or_else(|e| {
                panic!("{name} includes {reference:?}, which does not resolve: {e}")
            });
            let relative = resolved
                .as_str()
                .strip_prefix(root.as_str())
                .unwrap_or_else(|| {
                    panic!("{name} includes {reference:?}, which is outside the library directory")
                })
                .to_owned();
            let path = resolved.to_file_path().expect("a file URL");
            assert!(
                path.is_file(),
                "{name} includes {reference:?}, but {} does not exist",
                path.display()
            );
            if !bundled.iter().any(|(known, _)| *known == relative) {
                println!("cargo:rerun-if-changed={}", path.display());
                bundled.push((relative, path));
            }
        }
    }

    let mut documents_rs = String::new();
    for document in documents_in(&directory) {
        println!("cargo:rerun-if-changed={}", document.display());
        let name = document
            .file_name()
            .expect("a document has a file name")
            .to_string_lossy()
            .into_owned();
        documents_rs.push_str(&format!(
            "    ({name:?}, include_str!({:?})),\n",
            document.display().to_string()
        ));
    }

    let mut entries = String::new();
    for (relative, path) in bundled {
        entries.push_str(&format!(
            "    ({relative:?}, include_bytes!({:?})),\n",
            path.display().to_string()
        ));
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("set by cargo"));
    write(&out.join("bundled.rs"), &format!("&[\n{entries}]\n"));
    write(&out.join("documents.rs"), &format!("&[\n{documents_rs}]\n"));
}

/// The library documents directly in `directory`, YAML and notation,
/// sorted.
fn documents_in(directory: &Path) -> Vec<PathBuf> {
    let mut documents: Vec<PathBuf> = std::fs::read_dir(directory)
        .expect("a library directory is readable")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension == "yaml" || extension == "clj")
        })
        .collect();
    documents.sort();
    documents
}

/// The `.yaml` documents directly in `directory`, sorted.
fn yaml_in(directory: &Path) -> Vec<PathBuf> {
    let mut documents: Vec<PathBuf> = std::fs::read_dir(directory)
        .expect("a library directory is readable")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "yaml")
        })
        .collect();
    documents.sort();
    documents
}

/// Every `!include` reference under `fields`, in document order.
fn collect(fields: &[Field], out: &mut Vec<String>) {
    for field in fields {
        match &field.value {
            FieldValue::Include(include) => out.push(include.reference.clone()),
            FieldValue::Nested(nested) => collect(nested, out),
            FieldValue::Premises(premises) => {
                for premise in premises {
                    collect(&premise.bindings, out);
                }
            }
            _ => {}
        }
    }
}

fn write(path: &Path, contents: &str) {
    // Only rewrite on change, so an unchanged library does not dirty
    // the crate.
    if std::fs::read_to_string(path).ok().as_deref() != Some(contents) {
        std::fs::write(path, contents).expect("OUT_DIR is writable");
    }
}
