//! What the notebook library's rules make of the documents its page writes:
//! the page's own builders ([`tonk_inspector`]) or the command alone, written
//! on a space that has the library.

use serde_json::json;
use tonk_inspector::blocks::insert_notation;
use tonk_inspector::notation::create_notation;

use super::AppState;
use super::evaluate::{read_on, write_on};
use super::repository::{create_space_inner, install_component, seed_empty_branch};

/// A space with the notebook library, and so its scratch notebook: blocks `1`,
/// `2` and `3` under `N1`, `N5` and `N9`.
struct Space {
    state: AppState,
    repo: String,
}

const SCRATCH: &str = "id:notebook/scratch";

/// A second entry for the first block, as an earlier library left some.
const TWICE: &str = r#"(assert (id:notebook/scratch :notebook/at* {"NZ" id:notebook/scratch/1}))"#;

impl Space {
    async fn new() -> Self {
        let state = super::command::tests::native::test_state().await;
        let repo = create_space_inner(&state, "Notebooks", None).await.unwrap();
        let tonk = state.read().await;
        seed_empty_branch(&tonk, &repo, "main").await.unwrap();
        let notebook = install_component(&tonk, &repo, "main", "/library/notebook.clj");
        notebook.await.unwrap();
        drop(tonk);
        Self { state, repo }
    }

    async fn write(&self, document: &str) {
        let tonk = self.state.read().await;
        let branch = tonk.reactor.repository(&self.repo).branch("main");
        write_on(&tonk, branch, document.to_owned()).await;
    }

    /// What `query` asks one relation for: the value of every answer, a text
    /// without its quotes.
    async fn read(&self, query: &str) -> Vec<String> {
        let tonk = self.state.read().await;
        let branch = tonk.reactor.repository(&self.repo).branch("main");
        let rows = read_on(&tonk, branch, query.to_owned()).await.unwrap();
        let mut read: Vec<_> = rows.iter().map(|row| value(row)).collect();
        read.sort();
        read
    }

    /// The entries of `notebook`, `(position, block)`, in order.
    async fn entries(&self, notebook: &str) -> Vec<(String, String)> {
        let query = format!("(select ({notebook} :notebook/at* {{?at ?block}}))");
        let entry = |entry: &String| {
            let entry = entry.trim_matches(['{', '}']);
            let (at, block) = entry.split_once(' ').unwrap();
            (text(at), block.to_owned())
        };
        self.read(&query).await.iter().map(entry).collect()
    }

    /// The positions `block` holds in the scratch notebook.
    async fn positions(&self, block: &str) -> Vec<String> {
        let entries = self.entries(SCRATCH).await.into_iter();
        let entries = entries.filter(|(_, held)| held == block);
        entries.map(|(at, _)| at).collect()
    }

    /// What `notebook` says, block after block.
    async fn document(&self, notebook: &str) -> Vec<String> {
        let mut document = Vec::new();
        for (_, block) in self.entries(notebook).await {
            let query = format!("(select ({block} :block/source ?source))");
            document.extend(self.read(&query).await);
        }
        document
    }
}

/// `written`, without its quotes where it is a text.
fn text(written: &str) -> String {
    let quoted = written
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'));
    // A line break stands in a text as it is, which JSON doesn't have.
    let json = quoted.map(|text| format!("\"{}\"", text.replace('\n', "\\n")));
    json.map_or(written.to_owned(), |json| {
        serde_json::from_str(&json).unwrap()
    })
}

/// The value of the claim `row`, `(entity :relation value)`.
fn value(row: &str) -> String {
    let claim = row.trim_start_matches('(').strip_suffix(')').unwrap();
    text(claim.splitn(3, ' ').nth(2).unwrap())
}

/// Every block of the scratch notebook, and a new one wherever `new` says how
/// many stand before it, as the page writes them.
fn insert(new: &[(usize, &str)]) -> String {
    let mut order: Vec<_> = (1..=3).map(|n| Some(format!("{SCRATCH}/{n}"))).collect();
    for (before, _) in new.iter().rev() {
        order.insert(*before, None);
    }
    let created: Vec<_> = new.iter().map(|(_, source)| source.to_string()).collect();
    insert_notation(SCRATCH, &order, &created).unwrap()
}

/// A block placed holds that place alone, whatever it held.
#[dialog_common::test]
async fn it_places_a_block_out_of_every_entry_it_held() {
    let space = Space::new().await;
    for at in ["NX", "NX", "N1"] {
        space
            .write(&format!(
                r#"(:block/place! {{:subject {SCRATCH}/1 :notebook {SCRATCH} :key "{at}"}})"#
            ))
            .await;
        assert_eq!(space.positions("id:notebook/scratch/1").await, [at]);
        assert_eq!(space.entries(SCRATCH).await.len(), 3);
    }
}

/// A move leaves the block its new entry alone, though it held more than the
/// one the move names, and its source as it is.
#[dialog_common::test]
async fn it_moves_a_block_out_of_every_entry_it_held() {
    let space = Space::new().await;
    let before = space.document(SCRATCH).await;
    space.write(TWICE).await;
    assert_eq!(space.positions("id:notebook/scratch/1").await, ["N1", "NZ"]);
    space
        .write(&format!(
            r#"(:block/move! {{:subject {SCRATCH}/1 :notebook {SCRATCH} :from "N1" :key "N7"}})"#
        ))
        .await;
    assert_eq!(space.positions("id:notebook/scratch/1").await, ["N7"]);
    let after = space.document(SCRATCH).await;
    assert_eq!(
        after,
        [&before[1], &before[0], &before[2]].map(String::clone)
    );
}

#[dialog_common::test]
async fn it_removes_a_block_from_every_entry_it_held() {
    let space = Space::new().await;
    space.write(TWICE).await;
    space
        .write(&format!(
            r#"(:block/remove! {{:subject {SCRATCH}/1 :notebook {SCRATCH} :key "N1"}})"#
        ))
        .await;
    assert_eq!(
        space.positions("id:notebook/scratch/1").await,
        [] as [&str; 0]
    );
    assert_eq!(space.entries(SCRATCH).await.len(), 2);
}

/// A block entered twice is at its first entry, in each notebook for itself.
#[dialog_common::test]
async fn it_positions_a_block_at_its_first_entry() {
    let space = Space::new().await;
    space.write(TWICE).await;
    let stray = "(select (id:notebook/scratch/1 :block/stray-at* ?at))";
    let at = "(select (id:notebook/scratch/1 :block/at* ?at))";
    assert_eq!(space.read(stray).await, ["NZ"]);
    assert_eq!(space.read(at).await, ["N1"]);
    // And so a block typed after it stands after the entry the page shows.
    space.write(&insert(&[(1, "Hello world")])).await;
    let entries = space.entries(SCRATCH).await;
    let new = |(_, block): &&(String, String)| !block.starts_with(SCRATCH);
    let new: Vec<_> = entries.iter().filter(new).collect();
    let [(at, _)] = new[..] else {
        panic!("{entries:?}");
    };
    assert!("N1" < at.as_str() && at.as_str() < "N5", "{entries:?}");

    space
        .write(r#"(assert (id:notebook/other :notebook/at* {"A1" id:notebook/scratch/1}))"#)
        .await;
    assert_eq!(space.read(stray).await, ["NZ"]);
}

/// Runs of new blocks written in one document stand as they were typed, and
/// written once more they change nothing.
#[dialog_common::test]
async fn it_places_runs_of_inserts_in_document_order() {
    let space = Space::new().await;
    let runs = insert(&[
        (1, "middle one"),
        (1, "middle two"),
        (3, "tail one"),
        (3, "tail two"),
        (3, "tail three"),
    ]);
    space.write(&runs).await;
    let entries = space.entries(SCRATCH).await;
    let document = space.document(SCRATCH).await;
    let first = |source: &String| source.lines().next().unwrap_or_default().to_owned();
    let said: Vec<_> = document.iter().map(first).collect();
    assert_eq!(said[0], "# Scratch");
    assert_eq!(said[1..4], ["middle one", "middle two", "```dialog"]);
    assert_eq!(said[5..], ["tail one", "tail two", "tail three"]);

    space.write(&runs).await;
    assert_eq!(space.entries(SCRATCH).await, entries);
}

/// A notebook the page makes is its title and its draft's blocks, written by
/// the library's rules in the one commit.
#[dialog_common::test]
async fn it_creates_a_notebook_from_what_the_page_writes() {
    let space = Space::new().await;
    let title = "Groceries: a \"list\"";
    let draft = "# Groceries\n\nmilk\n\neggs";
    space
        .write(&create_notation("notebook:probe", title, draft).unwrap())
        .await;
    let named = "(select (notebook:probe :notebook/title ?title))";
    assert_eq!(space.read(named).await, [title]);
    assert_eq!(
        space.document("notebook:probe").await,
        ["# Groceries", "milk", "eggs"]
    );
}

/// A retitle names the notebook anew and makes none. Followed, as the palette
/// has it, it is told which notebook that was: no provider answers it, so
/// without its output nothing would say that it took. That is the session's,
/// and the branch holds none of it.
#[dialog_common::test]
async fn a_followed_retitle_says_which_notebook_it_renamed() {
    use tower::ServiceExt as _;

    let space = Space::new().await;
    let (app, _lsp) = crate::api_router_from_state(space.state.clone());
    let sent = json!({ "invoke": {
        "command": ":notebook/retitle", "record": { "subject": SCRATCH, "title": "Renamed" },
        "this": "cmd:retitle", "followed_at": 1_700_000_000_000.0
    } });
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(format!(
            "/api/repository/{}/branch/main/transact",
            space.repo
        ))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(sent.to_string()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert!(response.status().is_success(), "{}", response.status());

    let titles = "(select (?notebook :notebook/title ?title))";
    assert_eq!(space.read(titles).await, ["Renamed"]);
    let output =
        |layer: &str| format!("(select (cmd:retitle :notebook/retitled ?notebook :in {layer}))");
    assert_eq!(space.read(&output(":session")).await, [SCRATCH]);
    assert_eq!(space.read(&output(":memory")).await, [] as [&str; 0]);
}
