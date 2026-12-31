//! A library is installed whole and replaced whole, and what a person wrote
//! stays, on a space and on the profile. Most tests use a small library in
//! place of the shipped one: what matters is what changes between two.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::profile_library_tests::test_state;
use super::*;
use crate::reactor::BranchReference;
use crate::router::claim::RawClaim;
use crate::router::evaluate::{evaluate_body, read_on, write_on};

/// How core ships a name: as a command, whose rule writes it where nothing is
/// written yet. A page's path is a fact, which gives way to the space's own.
const DEFAULTS: &str = r#"
(concept :name/referent :the db.name/referent :as entity)
(concept :seed/name :the xyz.tonk.seed/name :as {:entity entity})
(induce {:when   #{(?this :seed/name! {:entity ?entity})
                   (unless (?this :name/referent _))}
         :assert #{(?this :name/referent ?entity)}})
(concept :page/path :the router.dialog/path :as any)
"#;

/// A library whose home and `/probe` are `home`, with a label for each of
/// `labels`.
fn library(home: &str, labels: &[&str]) -> String {
    let labels = labels.iter().map(|label| {
        format!(
            "(concept :probe/{label} :the xyz.example.probe/{label} :as text)\n\
             (assert (id:probe :probe/{label} \"as shipped\"))\n"
        )
    });
    format!(
        "{DEFAULTS}\n\
         (assert (id:tonk/space :seed/name! {{:entity probe:{home}}}))\n\
         {}\n{}",
        page(home),
        labels.collect::<String>()
    )
}

/// The page `name` at `/probe`.
fn page(name: &str) -> String {
    format!(
        "(view/html (?space :{name}/page [:p {name:?}]) (?space :name/referent _))\n\
         (assert (:{name}/page :page/path '[:probe]))"
    )
}

const ROUTES: &str = "(select (?page :page/path* '[:probe]))";
const HOME: &str = "(select (id:tonk/space :name/referent ?entity))";

fn label(name: &str) -> String {
    format!("(select (id:probe :probe/{name} ?label))")
}

/// The branch `main` of a repository, and the state it is in.
struct Branch<'a> {
    tonk: &'a TonkState,
    key: Option<String>,
}

impl<'a> Branch<'a> {
    fn profile(tonk: &'a TonkState) -> Self {
        Self { tonk, key: None }
    }

    /// A new space with `library`, named `Garden`.
    async fn space(tonk: &'a TonkState, library: &str) -> Self {
        Self::space_from(tonk, library::SPACE, library).await
    }

    /// [`Self::space`], of a library that came from `source`.
    async fn space_from(tonk: &'a TonkState, source: &str, library: &str) -> Self {
        let main = BranchConfiguration::default();
        let main = RepositoryConfiguration::default().branch(CONTENT_BRANCH, main);
        let subject = create_repository(tonk, "Garden", &main)
            .await
            .unwrap()
            .did();
        let key = subject.repo_key().to_owned();
        let named = repository_name_claims(&subject, "Garden", None).unwrap();
        let installed = install_fresh_from(tonk, &key, CONTENT_BRANCH, source, library, &named);
        installed.await.unwrap();
        Self {
            tonk,
            key: Some(key),
        }
    }

    fn key(&self) -> &str {
        self.key.as_deref().unwrap()
    }

    fn at(&self) -> BranchReference<'_> {
        match &self.key {
            Some(key) => self.tonk.reactor.repository(key).branch(CONTENT_BRANCH),
            None => {
                let profile = self.tonk.reactor.profile_repository();
                profile.branch(&self.tonk.active_branch)
            }
        }
    }

    async fn session(&self) -> crate::reactor::BranchSession {
        self.at().acquire(&self.tonk.operator).await.unwrap()
    }

    async fn write(&self, document: &str) {
        write_on(self.tonk, self.at(), document.to_owned()).await;
    }

    /// What `query` answers, or that something it names is not declared.
    async fn read(&self, query: &str) -> Option<Vec<String>> {
        read_on(self.tonk, self.at(), query.to_owned()).await.ok()
    }

    /// Install `library` over the seed the space runs, as a worker that ships
    /// it does when it opens the space.
    async fn upgrade(&self, library: &str) -> bool {
        let seed = installed_seed(self.tonk, self.key()).await.unwrap();
        let (key, session, current) = seed.expect("the space runs a seed");
        let installed = install_seed(self.tonk, &key, &session, current, library.to_owned());
        installed.await.unwrap()
    }

    async fn install(&self, library: &str) -> ProfileLibraryOutcome {
        let installed = reconcile_profile_library_from(self.tonk, library.to_owned());
        installed.await.unwrap()
    }

    /// Whether the space's branch says it is called `name`.
    async fn is_named(&self, name: &str) -> bool {
        let session = self.session().await;
        let subject = space_entity(self.key()).unwrap().to_string();
        let said = live_claims(self.tonk, &session, &[&subject]).await.unwrap();
        let name = dialog_corpus::Value::String(name.into());
        said.iter().any(|claim| claim.is == name)
    }

    /// How many installs are recorded: a space's of its seed, the profile's of
    /// its library.
    async fn installs(&self) -> usize {
        let session = self.session().await;
        match &self.key {
            Some(_) => installed_seeds(self.tonk, &session).await.unwrap().len(),
            None => {
                let installs = profile_library_installations(self.tonk, &session).await;
                installs.unwrap().len()
            }
        }
    }

    /// Every fact the install that runs wrote, those of its definitions too.
    async fn installed(&self) -> BTreeSet<String> {
        let session = self.session().await;
        let seed = read_installed_seed(self.tonk, &session)
            .await
            .unwrap()
            .unwrap();
        assert!(seed.complete);
        let wrote = assertions_at_version(self.tonk, &session, &seed.version).await;
        let wrote = wrote.unwrap().into_iter();
        wrote
            .map(|claim| format!("{} {} {:?}", claim.the, claim.of, claim.is))
            .collect()
    }
}

/// A new space has the whole library, its first home and routes with it, and
/// nothing of the commands those were. Its name isn't the library's, so no
/// upgrade takes it back.
#[dialog_common::test]
async fn a_space_has_its_library_whole_and_a_name_of_its_own() {
    let tonk = test_state().await;
    let shipped = library::document(library::SPACE).await.unwrap();
    let space = Branch::space(&tonk, &shipped).await;
    let says = says(&tonk, &shipped).await.unwrap();
    let installed = space.installed().await;
    for fact in &says.facts {
        let fact = format!("{} {} {:?}", fact.the, fact.of, fact.is);
        assert!(installed.contains(&fact), "{fact}");
    }
    let space_id = space_entity(space.key()).unwrap().to_string();
    assert!(!installed.iter().any(|fact| fact.contains(&space_id)));
    let shell = space
        .read("(select (?page :page/path* '[]))")
        .await
        .unwrap();
    assert!(shell[0].contains(":workspace/shell"), "{shell:?}");
    let home = space.read(HOME).await.unwrap();
    assert!(home[0].contains(":xyz.tonk/blank"), "{home:?}");
    // The blank canvas is of the space itself, which dialog says and no library.
    let blank = space.read("(select (?blank :tonk/blank {:subject ?subject}))");
    assert_eq!(blank.await.unwrap().len(), 1);
    let refused = space.read("(select (?blank :tonk/share-blocked {:detail ?detail}))");
    assert_eq!(refused.await.unwrap(), [] as [&str; 0]);
    let command = "xyz.tonk.seed/name:";
    assert!(!installed.iter().any(|fact| fact.starts_with(command)));

    assert!(!space.upgrade(&shipped).await);
    assert!(space.upgrade(&library("home", &[])).await);
    assert!(space.is_named("Garden").await);
}

/// A space keeps to the library it runs beside a record of a part of it,
/// whichever of the two hashes comes first.
#[dialog_common::test]
async fn a_space_keeps_its_library_beside_a_record_of_a_part() {
    let tonk = test_state().await;
    let part = library("part", &["part"]);
    let mut orders = BTreeSet::new();
    for release in 0.. {
        let first = format!("{}; release {release}\n", library("home", &["x"]));
        if !orders.insert(library::version(&first) < library::version(&part)) {
            continue;
        }
        let space = Branch::space(&tonk, &first).await;
        let source = "/library/issue.clj";
        let recorded = install_fresh_from(&tonk, space.key(), CONTENT_BRANCH, source, &part, &[]);
        recorded.await.unwrap();
        assert_eq!(space.installs().await, 2);
        assert!(space.upgrade(&library("home", &["x", "y"])).await);
        assert_eq!(space.installs().await, 1);
        for name in ["x", "y"] {
            assert_eq!(space.read(&label(name)).await.unwrap().len(), 1, "{name}");
        }
        let session = space.session().await;
        let runs = read_installed_seed(&tonk, &session).await.unwrap().unwrap();
        assert_eq!(runs.source, library::SPACE);
        if orders.len() == 2 {
            break;
        }
    }
}

/// What a library carried through a release and then dropped goes with the
/// next, what it shares with the last stays, and an earlier library installed
/// again is an upgrade like any other.
#[dialog_common::test]
async fn an_upgrade_leaves_what_a_first_install_would() {
    let tonk = test_state().await;
    let first = library("home", &["x", "y"]);
    let space = Branch::space(&tonk, &first).await;
    let wrote = space.installed().await;
    assert!(
        space
            .upgrade(&format!("{first}\n; a release that says the same\n"))
            .await
    );
    assert_eq!(space.installed().await, wrote);

    let next = library("moved", &["x", "z"]);
    assert!(space.upgrade(&next).await);
    assert!(
        space
            .read(&label("x"))
            .await
            .is_some_and(|rows| rows.len() == 1)
    );
    assert!(
        space
            .read(&label("z"))
            .await
            .is_some_and(|rows| rows.len() == 1)
    );
    assert_eq!(space.read(&label("y")).await, None);
    let home = space.read(HOME).await.unwrap();
    assert_eq!(home, ["(id:tonk/space :name/referent probe:moved)"]);
    let routes = space.read(ROUTES).await.unwrap();
    assert!(
        routes.len() == 1 && routes[0].contains(":moved/page"),
        "{routes:?}"
    );
    assert_eq!(space.installs().await, 1);

    assert!(space.upgrade(&first).await);
    assert_eq!(space.installed().await, wrote);
    assert_eq!(space.read(&label("z")).await, None);
}

/// Two devices that each installed a library before they synced leave two
/// records. The next upgrade takes back what each of them wrote.
#[dialog_common::test]
async fn an_upgrade_takes_back_every_install_recorded() {
    let tonk = test_state().await;
    let space = Branch::space(&tonk, &library("home", &["x"])).await;
    let beside = library("moved", &["y"]);
    let source = library::SPACE;
    let installed = install_fresh_from(&tonk, space.key(), CONTENT_BRANCH, source, &beside, &[]);
    installed.await.unwrap();
    assert_eq!(space.installs().await, 2);

    let next = library("next", &["z"]);
    assert!(space.upgrade(&next).await);
    assert_eq!(space.installs().await, 1);
    assert_eq!(space.read(&label("x")).await, None);
    assert_eq!(space.read(&label("y")).await, None);
    let home = space.read(HOME).await.unwrap();
    assert_eq!(home, ["(id:tonk/space :name/referent probe:next)"]);
    assert_eq!(space.read(ROUTES).await.unwrap().len(), 1);
    assert!(!space.upgrade(&next).await);
}

/// B-09: a space keeps the home and the route it was given, whatever the
/// library ships for them, before and after.
#[dialog_common::test]
async fn an_upgrade_keeps_the_home_and_the_route_a_space_wrote() {
    let tonk = test_state().await;
    let space = Branch::space(&tonk, &library("home", &[])).await;
    space
        .write("(assert (id:tonk/space :name/referent app:home))")
        .await;
    space.write(&page("own")).await;
    for next in ["home", "moved"] {
        assert!(
            space
                .upgrade(&format!("{}\n; next\n", library(next, &[])))
                .await
        );
        let home = space.read(HOME).await.unwrap();
        assert_eq!(home, ["(id:tonk/space :name/referent app:home)"]);
        let paths = space.read(ROUTES).await.unwrap();
        assert_eq!(paths.len(), 2, "the space's and the library's: {paths:?}");
        let session = space.session().await;
        let opened = crate::router::session::matched_route(&tonk, &session, "/probe").await;
        assert_eq!(opened.unwrap().to_string(), "own/page:");
    }
}

/// A component is an install of its own beside the space's. Its update takes
/// back what it alone said, and the space's leaves all that it says.
#[dialog_common::test]
async fn a_component_and_a_library_are_replaced_each_on_its_own() {
    const NOTEBOOK: &str = "/library/notebook.clj";
    let tonk = test_state().await;
    let shipped = library::document(library::SPACE).await.unwrap();
    let space = Branch::space(&tonk, &shipped).await;
    let install = || install_component(&tonk, space.key(), CONTENT_BRANCH, NOTEBOOK);
    assert!(install().await.unwrap());
    assert!(!install().await.unwrap(), "it is there already");
    let session = space.session().await;
    assert!(
        !upgrade_components(&tonk, space.key(), &session)
            .await
            .unwrap()
    );
    assert_eq!(space.installs().await, 2);

    // Core's `:site/concept` is one the notebook reads: without it the
    // notebook's own page is none.
    let titles = "(select (?notebook :notebook/title ?title))";
    let said = space.read(titles).await.unwrap();
    assert_eq!(said.len(), 1);
    assert!(
        space
            .upgrade(&format!("{shipped}\n; the next release\n"))
            .await
    );
    assert_eq!(space.read(titles).await.unwrap(), said);
    assert!(!install().await.unwrap());

    let notebook = read_installed_seed_in(&tonk, &session, NOTEBOOK).await;
    let notebook = notebook.unwrap().unwrap();
    let next = "(concept :page/path :the router.dialog/path :as any)";
    let updated = install_seed(&tonk, space.key(), &session, notebook, next).await;
    assert!(updated.unwrap());
    assert_eq!(space.read(titles).await, None);
    let shell = "(select (?page :page/path* '[]))";
    assert_eq!(space.read(shell).await.unwrap().len(), 1, "core's stays");
}

/// A component goes in and is brought up to date whatever a person has
/// declared, also a concept that shortens as one of the library's which the
/// component names (dialog-db#2798). It is read beside the library alone.
#[dialog_common::test]
async fn a_component_installs_beside_a_persons_concepts_of_the_same_short_names() {
    let tonk = test_state().await;
    let shipped = library::document(library::SPACE).await.unwrap();
    let space = Branch::space(&tonk, &shipped).await;
    let mut own = std::collections::BTreeMap::new();
    for (path, text) in tonk_library::files() {
        if !path.ends_with(".clj") || path.starts_with("profile") {
            continue;
        }
        let lines = text
            .lines()
            .filter(|line| !line.trim_start().starts_with(';'));
        let words: Vec<&str> = lines.flat_map(str::split_ascii_whitespace).collect();
        for said in words.windows(2) {
            if let [form, short] = said
                && form.ends_with("(concept")
            {
                let short = short.trim_start_matches(':');
                own.insert(short, format!("com.me.{short}"));
            }
        }
    }
    assert!(own.len() > 200, "{}", own.len());
    let declared = own
        .iter()
        .map(|(short, full)| format!("(concept :{short} :the {full} :as text)"));
    let declared = declared.collect::<Vec<_>>().join("\n");
    let written = evaluate_body(&tonk, space.key(), CONTENT_BRANCH, declared, true).await;
    written.unwrap();
    // Text that names one of them alone is refused now.
    assert_eq!(space.read("(select (?site :site/drawn ?is))").await, None);

    let mut count = 0;
    let mut refused = Vec::new();
    for (path, _) in tonk_library::files().filter(|(path, _)| !path.starts_with("profile")) {
        if !path.ends_with(".clj") || tonk_library::SPACE.contains(&path) {
            continue;
        }
        count += 1;
        let source = format!("/library/{path}");
        let installed = install_component(&tonk, space.key(), CONTENT_BRANCH, &source).await;
        if let Err(error) = installed {
            refused.push(format!("{path}: {error}"));
            continue;
        }
        if path != "notebook.clj" {
            continue;
        }
        // The next release of one, which no build has read ahead.
        let session = space.session().await;
        let text = library::document(&source).await.unwrap();
        let seed = read_installed_seed_in(&tonk, &session, &source).await;
        let seed = seed.unwrap().unwrap();
        let next = format!("{text}\n; the next release\n");
        let updated = install_seed(&tonk, space.key(), &session, seed, next).await;
        if let Err(error) = updated {
            refused.push(format!("{path}, updated: {error}"));
        }
    }
    assert!(count > 7, "{count}");
    assert_eq!(refused, [] as [&str; 0]);
}

/// Dialog sets a rule aside that closes a cycle through an absence, and says
/// it as a fact alone. No library has one.
#[dialog_common::test]
async fn no_rule_of_the_libraries_is_set_aside() {
    const ASIDE: &str = "(concept :rule/aside :the dialog.rule/quarantined :as entity)\n\
                         (select (?rule :rule/aside* ?concept))";
    let tonk = test_state().await;
    let shipped = library::document(library::SPACE).await.unwrap();
    let space = Branch::space(&tonk, &shipped).await;
    for (path, _) in tonk_library::files().filter(|(path, _)| !path.starts_with("profile")) {
        if path.ends_with(".clj") && !tonk_library::SPACE.contains(&path) {
            let source = format!("/library/{path}");
            let installed = install_component(&tonk, space.key(), CONTENT_BRANCH, &source).await;
            installed.unwrap_or_else(|error| panic!("{path}: {error}"));
        }
    }
    assert_eq!(space.read(ASIDE).await.unwrap(), [] as [&str; 0]);

    reconcile_profile_library(&tonk).await.unwrap();
    let profile = Branch::profile(&tonk);
    assert_eq!(profile.read(ASIDE).await.unwrap(), [] as [&str; 0]);
}

/// The profile's library replaces the one before it and nothing else: not what
/// a person wrote, nor what another source installed. A page that is open sees
/// what changed.
#[dialog_common::test]
async fn the_profiles_library_replaces_the_last_and_keeps_the_rest() {
    let tonk = test_state().await;
    let profile = Branch::profile(&tonk);
    let first = profile.install(&library("home", &["x", "y"])).await;
    assert_eq!(first, ProfileLibraryOutcome::Installed);
    profile
        .write(
            "(concept :person/name :the xyz.example.person/name :as text)\n\
             (assert (id:ada :person/name \"Ada\"))\n\
             (assert (:own/page :page/path '[:own]))",
        )
        .await;

    let session = profile.session().await;
    let query = serde_json::json!({
        "predicate": { "with": {
            "label": { "the": "xyz.example.probe/y", "as": "Text", "cardinality": "one" }
        } },
        "terms": { "this": "id:probe", "label": { "?": { "name": "label" } } }
    });
    let query: tonk_schema::query::Query = serde_json::from_value(query).unwrap();
    let mut page = session.subscribe(query.into_concept_query().unwrap(), None, 0);
    tonk.reactor.schedule_poll(Arc::clone(&session.state));
    tonk.reactor.run_scheduled_polls(&tonk.operator).await;
    while page.try_recv().is_ok() {}

    let next = library("moved", &["x"]);
    let replaced = profile.install(&next).await;
    assert!(matches!(replaced, ProfileLibraryOutcome::Repaired { .. }));
    let told = page.try_recv().expect("the page is told");
    assert!(String::from_utf8_lossy(&told).contains("retracted"));
    assert_eq!(profile.read(&label("y")).await, None);
    assert_eq!(profile.installs().await, 1);
    for (written, rows) in [
        ("(select (?person :person/name ?name))", 1),
        ("(select (?page :page/path '[:own]))", 1),
        (ROUTES, 1),
    ] {
        assert_eq!(
            profile.read(written).await.unwrap().len(),
            rows,
            "{written}"
        );
    }

    // Installed once more it is what stands, though the worker forgot, and
    // that is no commit.
    let head = session.handle().revision();
    tonk.profile_library.receipt.lock().unwrap().clear();
    assert_eq!(
        profile.install(&next).await,
        ProfileLibraryOutcome::Unchanged
    );
    assert_eq!(session.handle().revision(), head);
}

/// Something the library says that was changed under it, or lost, is as the
/// library says it once it's installed again: a claim of one value is that
/// value alone, whichever was written last.
#[dialog_common::test]
async fn the_library_has_the_last_word_on_what_it_says() {
    let library = library("home", &["x"]);
    for (lost, first) in [(true, false), (false, false), (false, true)] {
        let tonk = test_state().await;
        let profile = Branch::profile(&tonk);
        profile.install(&library).await;
        let claim = |text: &str| RawClaim {
            the: "xyz.example.probe/x".parse().unwrap(),
            of: "id:probe".parse().unwrap(),
            is: dialog_corpus::Value::String(text.into()),
            policy: dialog_corpus::Cardinality::Many,
        };
        let session = profile.session().await;
        let mut change = session.handle().transaction();
        if lost || first {
            change = change.retract(claim("as shipped"));
        }
        change = change.assert(claim("a person's"));
        if first {
            change = change.assert(claim("as shipped"));
        }
        let changed = change.commit().publish();
        changed.perform(&tonk.operator).await.unwrap();

        if lost {
            let repaired = profile.install(&library).await;
            assert!(matches!(repaired, ProfileLibraryOutcome::Repaired { .. }));
        }
        profile
            .install(&format!("{library}\n; the next release\n"))
            .await;
        let row = r#"(id:probe :probe/x "as shipped")"#;
        assert_eq!(
            profile.read(&label("x")).await.unwrap(),
            [row],
            "{lost} {first}"
        );
    }
}

/// Two that install at once, a space's upgrade or the profile's library, end
/// with one install.
#[dialog_common::test]
async fn two_that_install_at_once_end_with_one() {
    let tonk = test_state().await;
    let next = library("moved", &["x"]);
    let space = Branch::space(&tonk, &library("home", &["x"])).await;
    let (one, other) = futures_util::join!(space.upgrade(&next), space.upgrade(&next));
    assert!(one != other, "one of the two installs");
    assert_eq!(space.installs().await, 1);
    assert_eq!(space.read(ROUTES).await.unwrap().len(), 1);

    let profile = Branch::profile(&tonk);
    futures_util::join!(profile.install(&next), profile.install(&next));
    assert_eq!(profile.installs().await, 1);
    assert_eq!(profile.read(ROUTES).await.unwrap().len(), 1);
}

/// The worker reads its library once, for each profile it opens, and once more
/// where that failed.
#[dialog_common::test]
async fn the_profiles_library_is_fetched_once() {
    let tonk = test_state().await;
    tonk.profile_library.fail_next_acquisition();
    assert!(reconcile_profile_library(&tonk).await.is_err());
    let profile = Branch::profile(&tonk);
    assert_eq!(profile.installs().await, 0);

    let both = [(); 2].map(|()| reconcile_profile_library(&tonk));
    let both = futures_util::future::join_all(both).await;
    assert!(both.into_iter().all(|installed| installed.is_ok()));
    assert_eq!(profile.installs().await, 1);
    let mut other = test_state().await;
    other.shared_mut().profile_library = tonk.profile_library.clone();
    reconcile_profile_library(&other).await.unwrap();
    assert_eq!(tonk.profile_library.acquisition_count(), 2);
}

/// `trunk serve` gives the worker the library as it is edited. One that says
/// nothing readable is refused, and what stands stays.
#[dialog_common::test]
async fn a_library_that_does_not_read_changes_nothing() {
    let tonk = test_state().await;
    let edited = library("edited", &["x"]);
    let input = tonk.profile_library.replace_input(&tonk, &edited).await;
    reconcile_prepared_profile_library(&tonk, input.unwrap())
        .await
        .unwrap();
    let profile = Branch::profile(&tonk);
    let session = profile.session().await;
    let head = session.handle().revision();

    let broken = "(concept :probe/x";
    assert!(
        tonk.profile_library
            .replace_input(&tonk, broken)
            .await
            .is_err()
    );
    let installed = reconcile_profile_library_from(&tonk, broken.to_owned());
    assert!(installed.await.is_err());
    let stands = reconcile_profile_library(&tonk).await.unwrap();
    assert_eq!(stands, ProfileLibraryOutcome::Unchanged);
    assert_eq!(session.handle().revision(), head);
    assert_eq!(tonk.profile_library.acquisition_count(), 0);
}

/// An install's record names the commit that wrote it, exactly, or nothing.
#[test]
fn the_version_in_a_record_reads_back() {
    use dialog_corpus::history::{Edition, Origin, Version};
    let version = Version::new(Origin::from([7u8; 32]), Edition::new(3));
    let encoded = encode_seed_version(&version);
    assert_eq!(
        dialog_reactor::installs::decode_version(&encoded),
        Some(version)
    );
    assert_eq!(
        dialog_reactor::installs::decode_version("not-a-version"),
        None
    );
}

/// A check says what waits, from where the space's own library came, and
/// installs nothing. One that could not look says why, which is not the same
/// as nothing waiting.
#[dialog_common::test]
async fn a_check_says_whether_an_update_waits() {
    const WAITS: &str = "(select (?seed :seed/available {:source ?source}))";
    let tonk = test_state().await;
    let shipped = library::document(library::SPACE).await.unwrap();
    let earlier = format!("{shipped}\n; the release before\n");
    let space = Branch::space(&tonk, &earlier).await;
    let subject: Did = space_entity(space.key())
        .unwrap()
        .to_string()
        .parse()
        .unwrap();

    let found = run_seed_check(&tonk, &subject).await.unwrap().unwrap();
    assert_eq!(found.source, library::SPACE);
    assert_eq!(found.seed, library::version(&shipped));
    assert_eq!(found.replaces.to_string(), library::version(&earlier));
    let before = space.read(WAITS).await.unwrap().len();
    publish_available_seed(&tonk, &subject, &found).await;
    assert_eq!(space.read(WAITS).await.unwrap().len(), before + 1);
    let running = installed_seed(&tonk, space.key()).await.unwrap().unwrap().2;
    assert_eq!(running.seed, found.replaces, "nothing is installed");

    assert!(space.upgrade(&shipped).await);
    assert!(run_seed_check(&tonk, &subject).await.unwrap().is_none());

    let gone = Branch::space_from(&tonk, "/seeds/gone.clj", &library("home", &[])).await;
    let subject: Did = space_entity(gone.key())
        .unwrap()
        .to_string()
        .parse()
        .unwrap();
    let failed = run_seed_check(&tonk, &subject).await.err().unwrap();
    assert!(
        failed.contains("could not fetch /seeds/gone.clj"),
        "{failed}"
    );
}

/// A document that a component brings is the space's from then on. What a
/// person wrote over, what they took out of it and what they left alone stand
/// through two updates, and what a library says no more goes and comes back
/// with the one that says it again.
#[dialog_common::test]
async fn it_leaves_a_starting_text_to_the_space() {
    const NOTEBOOK: &str = "/library/notebook.clj";
    const SAID: &str = "Saves the notebook it wraps as a Markdown file on Cmd+S / Ctrl+S.";
    let tonk = test_state().await;
    let core = library::document(library::SPACE).await.unwrap();
    let space = Branch::space(&tonk, &core).await;
    let first = library::document(NOTEBOOK).await.unwrap();
    let installed = install_component(&tonk, space.key(), CONTENT_BRANCH, NOTEBOOK).await;
    assert!(installed.unwrap());
    let known = first.split("(assert").next().unwrap();
    for edit in [
        r##"(assert (id:notebook/scratch :notebook/title "My notes"))"##,
        r##"(assert (id:notebook/scratch/1 :block/source "# My list"))"##,
        r##"(retract (id:notebook/scratch :notebook/at* {"N9" id:notebook/scratch/3}))"##,
    ] {
        space.write(&format!("{known}\n{edit}")).await;
    }

    let session = space.session().await;
    let of = async |entity: &str| -> BTreeSet<String> {
        let found = live_claims(&tonk, &session, &[entity]).await.unwrap();
        let said = |claim: RawClaim| format!("{} {:?}", claim.the, claim.is);
        found.into_iter().map(said).collect()
    };
    let notebook = async || {
        let mut all = Vec::new();
        for part in ["", "/1", "/2", "/3"] {
            all.push(of(&format!("id:notebook/scratch{part}")).await);
        }
        all
    };
    let theirs = notebook().await;
    let holds = |part: usize, text: &str| theirs[part].iter().any(|said| said.contains(text));
    assert!(holds(0, "My notes") && holds(1, "# My list") && !holds(0, "N9"));
    assert!(holds(2, "?notebook :notebook/title ?title"));
    let described = async || {
        let element = of("tonk:element/notebook-save").await;
        element.iter().any(|said| said.contains(SAID))
    };
    assert!(described().await);

    let next = first
        .replace(SAID, "Another description.")
        .replace("A `dialog` fence is a live cell", "A fence is live")
        .replace("Query cells run on their own", "Cells run");
    assert!(next.contains("A fence is live") && next.contains("Cells run"));
    for (text, says) in [(next, false), (first, true)] {
        let current = read_installed_seed_in(&tonk, &session, NOTEBOOK).await;
        let current = current.unwrap().expect("the component is installed");
        let updated = install_seed(&tonk, space.key(), &session, current, text).await;
        assert!(updated.unwrap());
        assert_eq!(notebook().await, theirs);
        assert_eq!(described().await, says);
    }
}

/// A view that a person put in the place of the library's is the one that
/// draws, and stays the only one through an upgrade that ships its own again.
#[dialog_common::test]
async fn an_upgrade_leaves_a_view_a_person_changed() {
    const NOTEBOOK: &str = "/library/notebook.clj";
    const VIEW: &str = "(view/html (?n :notebook/ui ?ui) (?n :notebook/title ?title)
                         (?ui = [:p \"Mine: \" ?title]))";
    let tonk = test_state().await;
    let shipped = library::document(library::SPACE).await.unwrap();
    let space = Branch::space(&tonk, &shipped).await;
    let installed = install_component(&tonk, space.key(), CONTENT_BRANCH, NOTEBOOK).await;
    assert!(installed.unwrap());
    let session = space.session().await;
    let drawn = || async {
        let derives = format!("on:{}", "xyz.tonk.notebook.view/ui");
        let rules = dialog_corpus::Selector::new();
        let rules = rules.the("dialog.rule/derives".parse().unwrap());
        let rules = session.handle().claims().select(rules).to_owned();
        let rules = rules.perform(&tonk.operator).await.unwrap();
        let rules: Vec<Fact> = futures_util::TryStreamExt::try_collect(rules)
            .await
            .unwrap();
        let rules = rules.into_iter();
        let rules = rules.filter(|rule| format!("{:?}", rule.is).contains(&derives));
        rules.map(|rule| rule.of).collect::<Vec<_>>()
    };
    let theirs = drawn().await;
    assert_eq!(theirs.len(), 1, "{theirs:?}");
    // Two rules for one view are drawn beside each other: the person takes the
    // library's out as they write theirs.
    space
        .write(&format!("(uninstall {})\n{VIEW}", theirs[0]))
        .await;
    let mine = drawn().await;
    assert_eq!(mine.len(), 1, "{mine:?}");
    assert_ne!(mine, theirs);

    let notebook = read_installed_seed_in(&tonk, &session, NOTEBOOK).await;
    let notebook = notebook.unwrap().unwrap();
    let next = shipped_text(NOTEBOOK).await;
    let updated = install_seed(&tonk, space.key(), &session, notebook, next).await;
    assert!(updated.unwrap());
    assert_eq!(drawn().await, mine);
}

async fn shipped_text(source: &str) -> String {
    let text = library::document(source).await.unwrap();
    format!("{text}\n; the next release\n")
}

/// What an upgrade converts on its way is pushed as a move is.
#[dialog_common::test]
async fn it_pushes_what_an_upgrade_converts() {
    use dialog_corpus::{Cardinality, Fact, Statement, Update, Value};

    struct Raw(Fact);
    impl Statement for Raw {
        fn assert(self, update: &mut impl Update) {
            update.associate(self.0.the, self.0.of, self.0.is, Cardinality::One);
        }
        fn retract(self, update: &mut impl Update) {
            update.dissociate(self.0.the, self.0.of, self.0.is);
        }
    }

    let tonk = test_state().await;
    let space = Branch::space(&tonk, &library("first", &[])).await;
    let session = space.session().await;
    let mut brought = session.handle().transaction();
    for (the, is) in [
        (
            "db.attribute/id",
            Value::String("xyz.late.plant/name".into()),
        ),
        ("db.attribute/as", Value::Entity("text:".parse().unwrap())),
        ("db.attribute/pick", Value::Entity("last:".parse().unwrap())),
    ] {
        brought = brought.assert(Raw(Fact {
            the: the.parse().unwrap(),
            of: "the:7cVfgArCheMR6Cs4t6vz5rfnqd56vZq4ndaBrY5xkxXy"
                .parse()
                .unwrap(),
            is,
        }));
    }
    let brought = brought.commit().perform(&tonk.operator).await;
    brought
        .unwrap()
        .publish()
        .perform(&tonk.operator)
        .await
        .unwrap();
    tonk.sync_queue.forget(space.key());
    let waits = || {
        let unlooked = tonk.reactor.unlooked();
        unlooked
            .iter()
            .any(|(repo, at)| repo == space.key() && at == CONTENT_BRANCH)
    };
    assert!(waits());
    space.upgrade(&library("second", &[])).await;
    assert!(!waits(), "the upgrade converted it");
    assert!(tonk.sync_queue.is_dirty(space.key()), "nothing pushes it");
}
