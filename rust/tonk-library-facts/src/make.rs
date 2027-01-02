//! Reading the library, as the app does where it has nothing made: a source
//! on its own, and a component after the space's library.

use dialog_peer::helpers::{test_repo, test_session_with_peer};
use tonk_document::{Document, Says, Stored};
use tonk_library::{Bundled, PROFILE, SPACE, document, include, root};

/// The components a space can install, by their files, where reading them takes
/// longest. The two editors and the languages are not among them: they are
/// mostly scripts, quick to read and large, and what is made is part of the
/// worker, which every new person downloads.
const COMPONENTS: [&str; 5] = [
    "meta.clj",
    "notebook.clj",
    "table.clj",
    "tree-inspector.clj",
    "version-control.clj",
];

/// Each source of the library by the name its install is recorded under, with
/// the version of its text and what that says.
pub async fn make() -> Vec<(String, String, Says)> {
    let (env, peer) = test_session_with_peer().await;
    let repo = test_repo(&env, &peer).await;
    let empty = repo.branch("empty").open().perform(&env).await;
    let empty = empty.expect("a branch opens");
    let after = repo.branch("space").open().perform(&env).await;
    let after = after.expect("a branch opens");

    let mut made = Vec::new();
    for (name, files) in [("core.clj", SPACE), ("profile.clj", PROFILE)] {
        let text = whole(files).await;
        let says = Document::read(&empty, &text, &env).await;
        let says = says.unwrap_or_else(|error| panic!("{name}: {error}"));
        if files == SPACE {
            let facts = Stored(says.facts.clone());
            let batch = after.transaction().assert(facts).commit().perform(&env);
            let batch = batch.await.expect("the library is written");
            let landed = batch.publish().perform(&env).await;
            landed.expect("the library is written");
        }
        made.push((source(name), version(&text), says));
    }
    for name in COMPONENTS {
        let text = whole(&[name]).await;
        let says = Document::read(&after, &text, &env).await;
        let says = says.unwrap_or_else(|error| panic!("{name}: {error}"));
        made.push((source(name), version(&text), says));
    }
    made
}

/// `files` as the app is served them: one text, what they include put in.
async fn whole(files: &[&str]) -> String {
    let texts = files.iter().map(|file| document(file).expect(file));
    let text = texts.collect::<Vec<_>>().join("\n");
    let whole = include(&text, &root(), &Bundled).await;
    whole.expect("the library has what it includes").text
}

fn source(name: &str) -> String {
    format!("/library/{name}")
}

/// The version an install of `text` is recorded under. The worker finds what
/// is made by it, so a test there says that it is the worker's own.
fn version(text: &str) -> String {
    format!("seed:{}", blake3::hash(text.as_bytes()).to_hex())
}
