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
//! a browser asks for those alone, and then holds none of the files; and
//! `made.rs`: when the library was made, by which the later of two is known.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// The library directory, relative to this crate.
const LIBRARY: &str = "../tonk-core/assets/library";

/// The time of the commit that is built, in seconds since 1970, for a build
/// that has no repository around it to ask.
const COMMIT_TIME: &str = "TONK_COMMIT_TIME";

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
    let made = made(&directory);
    if made.is_none() {
        println!(
            "cargo:warning=no commit time: set {COMMIT_TIME}, or this library replaces none \
             that has one"
        );
    }
    let made = made.map(|made| made.to_string()).unwrap_or_default();
    std::fs::write(out.join("made.rs"), format!("\"made:{made}\"\n")).expect("OUT_DIR is writable");
}

/// When the library in `directory` was made, in seconds since 1970: the time
/// of the commit it is built from. While it is worked on, in a debug build or
/// with changes that are not committed, it is the time of this build, so that
/// each edit is later than the last. A number that somebody set to a time to
/// come is refused: other devices would take it for none.
fn made(directory: &Path) -> Option<u64> {
    const DAY: u64 = 24 * 60 * 60;

    println!("cargo:rerun-if-env-changed={COMMIT_TIME}");
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.expect("the clock is past 1970").as_secs();
    if let Ok(set) = std::env::var(COMMIT_TIME) {
        let made = set.trim().parse();
        let made = made.unwrap_or_else(|_| panic!("{COMMIT_TIME} is seconds, not {set:?}"));
        assert!(made <= now + DAY, "{COMMIT_TIME} is a time to come: {made}");
        return Some(made);
    }
    if std::env::var("PROFILE").is_ok_and(|profile| profile == "debug") {
        return Some(now);
    }
    let git = |arguments: &[&str]| {
        let mut git = Command::new("git");
        let said = git.current_dir(directory).args(arguments).output().ok()?;
        let said = said.status.success().then_some(said.stdout)?;
        Some(String::from_utf8(said).ok()?.trim().to_owned())
    };
    // Another commit is another time, whether or not it changed the library.
    if let Some(log) = git(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "logs/HEAD",
    ]) && Path::new(&log).exists()
    {
        println!("cargo:rerun-if-changed={log}");
    }
    match git(&["status", "--porcelain", "--", "."])?.is_empty() {
        true => git(&["log", "-1", "--format=%ct"])?.parse().ok(),
        false => Some(now),
    }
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
