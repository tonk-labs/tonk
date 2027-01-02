//! Read the library's documents once, for every device that installs them.
//!
//! What a document says depends on its text and on the Dialog that reads it,
//! and both are fixed when the app is built: the Dialog compiled here is the
//! one the app is built with. The output is `made.rs`, a list of
//! `(source, version, facts)`, and one file of facts for each document.

#[path = "src/make.rs"]
mod make;
#[path = "src/rows.rs"]
mod rows;

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/make.rs");
    println!("cargo:rerun-if-changed=src/rows.rs");
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("set by cargo"));
    // A check of a large document goes deep, and deeper where the build
    // script is not optimized.
    let reads = std::thread::Builder::new().stack_size(64 * 1024 * 1024);
    let reads = reads.spawn(|| {
        let runtime = tokio::runtime::Builder::new_current_thread().build();
        runtime.expect("a runtime").block_on(make::make())
    });
    let made = reads.expect("a thread").join().expect("the library reads");

    let mut list = String::new();
    for (at, (source, version, says)) in made.iter().enumerate() {
        let file = out.join(format!("{at}.facts"));
        std::fs::write(&file, rows::write(says)).expect("OUT_DIR is writable");
        let file = file.display().to_string();
        list.push_str(&format!(
            "    Made {{ source: {source:?}, version: {version:?}, facts: include_bytes!({file:?}) }},\n"
        ));
    }
    std::fs::write(out.join("made.rs"), format!("&[\n{list}]\n")).expect("OUT_DIR is writable");
}
