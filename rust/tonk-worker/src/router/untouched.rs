//! While 0.6 is tried out, a build made with no switch moves nothing an
//! earlier release wrote and pushes nothing of it: neither the worker nor
//! the agent peer, which is a worker of its own.
//!
//! Each of the tests of that compares the heads of the replica's branches and everything
//! the service stores, and shows at the end, by asking for the move, that
//! a push would have been seen. They run natively, where the service is; in
//! a browser `drawn_view`'s
//! `it_draws_a_space_of_an_earlier_release_once_its_person_asks` holds the
//! worker to it.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
};
use dialog_repository::Revision;
use tonk_access_service::helpers::AccessServiceAddress;

use super::account_state::tests::ready_account_state;
use super::evaluate::evaluate_body;
use super::repository::{create_space_inner, enable_sync_inner};
use super::{AppState, drain_sync, library, sync_repository};
use crate::TonkState;

/// The space `garden`, as tonk 0.9.5 wrote it.
const GARDEN: &[u8] = include_bytes!("../../../tonk-migration/tests/stores/garden.json.zst");

const NOTE: &str = "(concept :note/title :the com.example.note/title :as text)";

/// The branches of the space `key`, and that of the profile, which is the
/// account's where one is signed in.
async fn sessions(tonk: &TonkState, key: &str) -> Vec<dialog_reactor::BranchSession> {
    let space = tonk.reactor.repository(key);
    let profile = tonk.reactor.profile_repository();
    let mut found = Vec::new();
    for branch in [
        space.branch("main"),
        space.branch("meta"),
        profile.branch(&tonk.active_branch),
    ] {
        found.push(branch.acquire(&tonk.operator).await.expect("it opens"));
    }
    found
}

/// Whether each of [`sessions`] is in an earlier layout, and its head.
pub(super) async fn stands(state: &AppState, key: &str) -> Vec<(bool, Option<Revision>)> {
    let tonk = state.read().await.clone();
    let mut stands = Vec::new();
    for session in sessions(&tonk, key).await {
        let branch = session.handle();
        let earlier = branch.needs_migration(&tonk.operator).await.unwrap();
        stands.push((earlier, branch.revision()));
    }
    stands
}

/// Leave the branches `which` of [`sessions`] as an earlier release did: in
/// its layout, under a head minted in its format.
pub(super) async fn lay_out_earlier(state: &AppState, key: &str, which: std::ops::Range<usize>) {
    use dialog_capability::identity::Fields;
    use dialog_effects::authority::Attest;

    let tonk = state.read().await.clone();
    for session in &sessions(&tonk, key).await[which] {
        let branch = session.handle();
        let disowned = tonk_migration::helpers::disown(branch, &tonk.operator).await;
        disowned.expect("nothing says that it is of this release");
        let earlier = branch.rekey_storage(0).perform(&tonk.operator).await;
        earlier.expect("laid out");
        let mut head = branch.revision().expect("a head");
        head.format = Fields::at_level(0);
        let signed = Attest::new(head.payload()).perform(&tonk.operator).await;
        head.signature = signed.expect("signed");
        let reset = branch.reset(head).perform(&tonk.operator).await;
        reset.expect("its head is of that release");
    }
}

/// Write the note `title`, having the worker push it when it syncs next.
pub(super) async fn write(state: &AppState, key: &str, title: &str) -> Result<(), String> {
    let tonk = state.read().await.clone();
    let document = format!("{NOTE}\n(assert (id:note :note/title \"{title}\"))");
    let written = evaluate_body(&tonk, key, "main", document, true).await;
    tonk.sync_queue.mark_dirty(key, 0.0);
    written.map(|_| ()).map_err(|error| error.to_string())
}

/// What `service` stores of the space `key`.
pub(super) async fn stored_of(service: &AccessServiceAddress, key: &str) -> Vec<(String, String)> {
    let stored = service.stored().await.expect("the store answers");
    let of = |(name, _): &(String, String)| name.contains(key);
    stored.into_iter().filter(of).collect()
}

/// A founder signed in to an account, with a space it synced, and the link
/// it invites with.
async fn founder() -> (
    AppState,
    dialog_common::helpers::Service<
        AccessServiceAddress,
        tonk_access_service::helpers::AccessServer,
    >,
    String,
    String,
) {
    let (tonk, service, _root, remote) = ready_account_state(None).await;
    let state: AppState = Arc::new(crate::StateLock::new(tonk));
    let key = create_space_inner(&state, "Held", None).await.unwrap();
    enable_sync_inner(&state, &key, &remote).await.unwrap();
    write(&state, &key, "Milk").await.unwrap();
    let origin = crate::axum::RequestOrigin::parse("https://local.example/");
    let Json(invited) = super::create_invite::create_invite(
        State(state.clone()),
        Path(key.clone()),
        Extension(origin.unwrap_or_else(|_| panic!("the origin parses"))),
        axum::body::Bytes::new(),
    )
    .await
    .expect("the founder invites");
    sync_repository(&state, &key).await.unwrap();
    drain_sync(&state).await;
    let link = invited.url().to_string();
    (state, service, key, link)
}

/// A new space of `state` that follows `remote`, stored as 0.9.5 stored
/// [`GARDEN`]: the head it wrote with all that is under it. Whoever has the
/// space open already doesn't see it. Its routing key.
async fn garden(state: &AppState, remote: &str) -> String {
    let key = create_space_inner(state, "Garden", None).await.unwrap();
    enable_sync_inner(state, &key, remote).await.unwrap();
    store_garden(state, &key).await;
    key
}

/// Put [`GARDEN`] in the place of what the space `key` of `state` holds.
pub(super) async fn store_garden(state: &AppState, key: &str) {
    let mut packed = ruzstd::decoding::StreamingDecoder::new(GARDEN).unwrap();
    let mut unpacked = Vec::new();
    std::io::copy(&mut packed, &mut unpacked).unwrap();
    let files: std::collections::BTreeMap<String, String> =
        serde_json::from_slice(&unpacked).unwrap();

    let at = state.read().await.registry.space_location(key).directory;
    let dialog_effects::storage::Directory::At(spaces) = at else {
        panic!("a native worker stores in a directory");
    };
    let space = std::path::Path::new(&spaces).join(key);
    assert!(space.join("memory/branch/main/revision").is_file());
    for (path, held) in files {
        let Some(path) = path.strip_prefix("moved/") else {
            continue;
        };
        let of_main = ["archive/", "blob/", "memory/branch/main/"];
        if of_main.iter().any(|part| path.starts_with(part)) && !path.ends_with("/tracking") {
            let path = space.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, hex::decode(held).unwrap()).unwrap();
        }
    }
}

/// The same installation as `state`, as a worker that starts finds it.
pub(super) async fn started_again(state: &AppState) -> Result<AppState, crate::TonkWorkerError> {
    let tonk = state.read().await.clone();
    let name = tonk.profile_name.clone();
    // Its profile and the directory of its spaces are side by side.
    let dialog_effects::storage::Directory::At(spaces) =
        tonk.registry.space_location(&name).directory
    else {
        panic!("a native worker stores in a directory");
    };
    let directory = std::path::Path::new(&spaces).parent().unwrap();
    let directory = directory.to_string_lossy().into_owned();
    let directory = dialog_effects::storage::Directory::At(directory);
    let registry = crate::device::Registry::new(name.clone(), directory);
    let storage = registry.storage().await?;
    let profile = registry.open_profile(&storage, &name).await?;
    let tonk = crate::worker::boot_state(storage, name, profile, registry).await?;
    Ok(Arc::new(crate::StateLock::new(tonk)))
}

#[dialog_common::test]
async fn the_worker_leaves_a_space_and_an_account_of_an_earlier_release() {
    let _trial = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Trial);
    let (state, service, key, _) = founder().await;
    // Not pushed yet: a worker that syncs has something to push.
    write(&state, &key, "Oats").await.unwrap();
    let garden = garden(&state, &service.address.ucan_endpoint()).await;
    let state = started_again(&state).await.expect("the worker starts");

    lay_out_earlier(&state, &key, 0..2).await;
    let heads = stands(&state, &key).await;
    let stored = stored_of(&service.address, &key).await;
    assert!(!stored.is_empty(), "the space is on the service");
    assert!(heads[0].0 && heads[1].0 && !heads[2].0, "{heads:?}");

    // The space alone, by the worker that runs and by one that starts.
    let again = started_again(&state).await.expect("the worker starts");
    let grows = stands(&state, &garden).await;
    assert!(grows[0].0, "0.9.5 wrote it: {grows:?}");
    let grown = stored_of(&service.address, &garden).await;
    for worker in [&state, &again] {
        for space in [&key, &garden] {
            let refused = write(worker, space, "Tea").await.unwrap_err();
            assert!(refused.contains("an earlier tonk wrote this"), "{refused}");
            let _ = sync_repository(worker, space).await;
        }
        drain_sync(worker).await;
        // An update of tonk is not what it waits for.
        let tonk = worker.read().await.clone();
        for space in [&key, &garden] {
            assert!(!tonk.sync_queue.is_held(space, "main"));
        }
        assert_eq!(stands(worker, &key).await[..2], heads[..2]);
        assert_eq!(stored_of(&service.address, &key).await, stored);
        assert_eq!(stands(worker, &garden).await[..2], grows[..2]);
        assert_eq!(stored_of(&service.address, &garden).await, grown);
    }

    // The account too, with a commit of its own that is not pushed.
    lay_out_earlier(&state, &key, 2..3).await;
    let heads = stands(&state, &key).await;
    let stored = service.address.stored().await.unwrap();
    assert!(heads.iter().all(|(earlier, _)| *earlier), "{heads:?}");
    for _ in 0..2 {
        drain_sync(&state).await;
        let tonk = state.read().await.clone();
        let _ = super::account_state::ensure_account_state_swept(&tonk).await;
        assert_eq!(stands(&state, &key).await, heads);
        assert_eq!(service.address.stored().await.unwrap(), stored);
    }
    let refused = started_again(&state).await.err();
    let refused = refused.expect("a worker does not start on it").to_string();
    assert!(refused.contains("an earlier tonk wrote this"), "{refused}");
    assert_eq!(stands(&state, &key).await, heads);
    assert_eq!(service.address.stored().await.unwrap(), stored);

    // Asked for, all are moved, and the service has them.
    let tonk = state.read().await.clone();
    let space = sessions(&tonk, &key).await[0].handle().of().clone();
    library::convert_space(&space);
    let of_garden = sessions(&tonk, &garden).await[0].handle().of().clone();
    library::convert_space(&of_garden);
    library::convert(sessions(&tonk, &key).await[2].handle());
    let asked = started_again(&state).await.expect("the worker starts");
    write(&asked, &key, "Tea").await.unwrap();
    sync_repository(&asked, &key).await.unwrap();
    write(&asked, &garden, "Tea").await.unwrap();
    sync_repository(&asked, &garden).await.unwrap();
    drain_sync(&asked).await;
    assert_ne!(stored_of(&service.address, &garden).await, grown);
    let moved = stands(&asked, &key).await;
    // `meta` is moved by what writes it next.
    assert!(!moved[0].0 && !moved[2].0, "{moved:?}");
    assert_ne!(service.address.stored().await.unwrap(), stored);
    service.stop().await.unwrap();
}

/// Every file below `at`, with what it holds.
fn files(at: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut found = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(at).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            let held = std::fs::read(&path).unwrap();
            found.insert(path, held);
        }
    }
    found
}

/// The directory that the installation of `state` stores in.
async fn stored_in(state: &AppState) -> std::path::PathBuf {
    let tonk = state.read().await.clone();
    let at = tonk.registry.space_location(&tonk.profile_name).directory;
    let dialog_effects::storage::Directory::At(spaces) = at else {
        panic!("a native worker stores in a directory");
    };
    std::path::Path::new(&spaces).parent().unwrap().to_owned()
}

/// A page that failed is loaded again, and the worker starts once more each
/// time. A trial starts on the profile of an earlier release at none of them,
/// and writes nothing: with an account whose server answers or is out of
/// reach, and with no account.
#[dialog_common::test]
async fn a_trial_starts_on_the_profile_of_an_earlier_release_at_no_try() {
    let _trial = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Trial);
    let never = async |state: &AppState| {
        let at = stored_in(state).await;
        let held = files(&at);
        assert!(!held.is_empty());
        for start in 1..=3 {
            let refused = started_again(state).await.err();
            let refused = refused.expect("a worker does not start on it").to_string();
            assert!(
                refused.contains("this build is a trial"),
                "{start}: {refused}"
            );
            assert!(files(&at) == held, "start {start} wrote something");
        }
    };

    let (state, service, key, _) = founder().await;
    let state = started_again(&state).await.expect("the worker starts");
    let tonk = state.read().await.clone();
    let (_, swept) = super::account_state::ensure_account_state_swept(&tonk).await;
    swept.expect("the account follows its server");
    lay_out_earlier(&state, &key, 2..3).await;
    let stored = service.address.stored().await.unwrap();
    never(&state).await;
    let answers = service.address.ucan_endpoint();
    follow(&state, &key, &answers, "http://127.0.0.1:9").await;
    never(&state).await;
    assert_eq!(service.address.stored().await.unwrap(), stored);
    service.stop().await.unwrap();

    let alone = super::command::tests::native::test_state().await;
    let key = create_space_inner(&alone, "Alone", None).await.unwrap();
    let alone = started_again(&alone).await.expect("the worker starts");
    lay_out_earlier(&alone, &key, 2..3).await;
    never(&alone).await;
}

/// The first look at the library of a space 0.9.5 wrote moves the space, and
/// goes by what the move recorded, not by the library that stood before. The
/// library of the next release then takes its place, once.
#[dialog_common::test]
async fn it_updates_the_library_of_a_space_it_moved() {
    use super::repository::{Offer, install_seed, upgrade_seed};
    use dialog_reactor::installs;

    let (state, service, _, _) = founder().await;
    let key = garden(&state, &service.address.ucan_endpoint()).await;
    let state = started_again(&state).await.expect("the worker starts");
    let tonk = state.read().await.clone();
    let session = &sessions(&tonk, &key).await[0];
    let main = session.handle();
    library::convert(main);

    let earlier = stored_of(&service.address, &key).await;
    tonk.sync_queue.forget(&key);
    let updated = upgrade_seed(&tonk, &key).await;
    assert!(!updated.expect("the move brought this library"));
    // With no edit after it, the move is what the next sync pushes, also for
    // a space followed at its server, which no sweep looks at.
    assert!(tonk.sync_queue.is_dirty(&key));
    tonk.sync_queue.watched(&key);
    // A drain gives way to one that is running, which can be another test's.
    while tonk.sync_queue.is_dirty(&key) {
        drain_sync(&state).await;
        tokio::task::yield_now().await;
    }
    assert_ne!(stored_of(&service.address, &key).await, earlier);
    assert!(!main.needs_migration(&tonk.operator).await.unwrap());
    let installed = async || installs::installed(main, &tonk.operator).await.unwrap();
    let [moved] = <[_; 1]>::try_from(installed().await).expect("one library");
    assert_eq!(moved.source, installs::SPACE);

    let next = library::document(installs::SPACE).await.unwrap() + "\n; the next release\n";
    let version = library::version(&next);
    let updated = install_seed(&tonk, &key, session, moved, Offer::of(next).asked()).await;
    assert!(updated.expect("the next library installs"));
    let [now] = <[_; 1]>::try_from(installed().await).expect("one library");
    assert_eq!(now.seed.to_string(), version);
    service.stop().await.unwrap();
}

/// `body` posted to `route` of the space `key`, by tonk's own page.
async fn post(state: &AppState, key: &str, route: &str, body: String) -> axum::response::Response {
    use tower::ServiceExt as _;

    let (app, _) = crate::api_router_from_state(state.clone());
    let at = format!("/api/repository/{key}/branch/main/{route}");
    let request = axum::http::Request::post(at).header("content-type", "application/json");
    let mut request = request.body(axum::body::Body::from(body)).unwrap();
    request.extensions_mut().insert(super::OwnPage);
    app.oneshot(request).await.unwrap()
}

/// The stream of a view of the space `key`.
async fn open_view(state: &AppState, key: &str) -> axum::body::Body {
    let ask = serde_json::json!({
        "model": "com.example.note/title", "view": "ui", "wire": dialog_html::wire::VERSION,
    });
    let answer = post(state, key, "view", ask.to_string()).await;
    answer.into_body()
}

/// What `page` is told, up to `word`.
async fn hear(page: &mut axum::body::Body, word: &str) -> String {
    use http_body_util::BodyExt as _;

    let mut said = String::new();
    while !said.contains(word) {
        let next = tokio::time::timeout(std::time::Duration::from_secs(30), page.frame()).await;
        let frame = next.unwrap_or_else(|_| panic!("only this was said: {said}"));
        let frame = frame.expect("the stream goes on").unwrap();
        said.push_str(std::str::from_utf8(&frame.into_data().unwrap()).unwrap());
    }
    said
}

/// A page opens several streams at once. The first of them tries the move and
/// keeps its turn while it waits for the person: each of the others is told
/// what it waits for too, the one that has the button among them.
#[dialog_common::test]
async fn every_stream_of_a_page_is_told_what_its_space_waits_for() {
    let (state, service, key, _) = founder().await;
    lay_out_earlier(&state, &key, 0..1).await;
    let mut pages = Vec::new();
    for _ in 0..4 {
        pages.push(open_view(&state, &key).await);
    }
    for page in &mut pages {
        hear(page, "earlier-release").await;
    }

    let chosen = post(&state, &key, "move/convert", String::new()).await;
    assert!(chosen.status().is_success(), "{chosen:?}");
    // Each goes on with the moved space, from which the test took the note's
    // definition with all else that this release wrote.
    for page in &mut pages {
        hear(page, r#"{"absent":"model"}"#).await;
    }
    drop(pages);
    service.stop().await.unwrap();
}

/// A space an earlier release wrote here and a later one moved on its server
/// takes an update of tonk: its page says so and offers no move, and choosing
/// one all the same, a write and a sync change nothing.
#[dialog_common::test]
async fn a_space_a_later_release_moved_on_its_server_takes_an_update() {
    let (state, service, key, _) = founder().await;
    lay_out_earlier(&state, &key, 0..1).await;
    let tonk = state.read().await.clone();
    let main = sessions(&tonk, &key).await.remove(0);
    super::account_state::tests::move_upstream(&tonk, main.handle()).await;
    library::convert(main.handle());
    let heads = stands(&state, &key).await;
    let stored = stored_of(&service.address, &key).await;

    let mut page = open_view(&state, &key).await;
    let said = hear(&mut page, "update-needed").await;
    assert!(!said.contains("waits-for") && !said.contains("earlier-release"));

    let chosen = post(&state, &key, "move/convert", String::new()).await;
    assert_eq!(chosen.status().as_u16(), 426);
    let refused = write(&state, &key, "Tea").await.unwrap_err();
    assert!(refused.contains("update the app"), "{refused}");
    let _ = sync_repository(&state, &key).await;
    drain_sync(&state).await;
    assert!(tonk.sync_queue.is_held(&key, "main"));
    assert!(!super::repository::has_arrived(&tonk, &key).await);
    assert_eq!(stands(&state, &key).await[..1], heads[..1]);
    assert_eq!(stored_of(&service.address, &key).await, stored);
    drop(page);
    service.stop().await.unwrap();
}

#[cfg(feature = "native-host")]
#[dialog_common::test]
async fn the_agent_peer_leaves_a_space_and_a_profile_of_an_earlier_release() {
    let _trial = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Trial);
    use super::LocalPeer;
    use serde_json::json;

    let (_founder, service, key, link) = founder().await;
    let root = std::env::temp_dir().join(format!("tonk-peer-{}", rand::random::<u64>()));
    let mut peer = LocalPeer::open(root.clone()).await.unwrap();
    let joined = peer.call("tonk_join", &json!({ "link": link })).await;
    let space = joined.expect("the peer joins")["subject"].clone();
    let note = |title: &str| {
        let document = format!("{NOTE}\n(assert (id:note :note/title \"{title}\"))");
        json!({ "space": space, "document": document })
    };
    let written = peer.call("tonk_evaluate", &note("Oats")).await;
    written.expect("the peer writes");
    let state = peer.sync_state();
    // Not pushed yet: a peer that syncs has something to push.
    write(&state, &key, "Tea").await.unwrap();

    lay_out_earlier(&state, &key, 0..2).await;
    let heads = stands(&state, &key).await;
    let stored = service.address.stored().await.unwrap();
    assert!(heads[0].0 && heads[1].0, "{heads:?}");
    let again = LocalPeer::open(root.clone()).await.expect("it opens");
    for mut peer in [peer, again] {
        peer.call("tonk_list_spaces", &json!({})).await.unwrap();
        for tool in ["tonk_query", "tonk_evaluate", "publish_retained"] {
            let refused = peer.call(tool, &note("Rye")).await;
            let refused = refused.expect_err("the space is held");
            assert!(refused.contains("for its person to decide"), "{refused}");
            assert!(!refused.contains(dialog_reactor::trial::CONVERT));
        }
        // By a page the space draws, whose requests the peer relays.
        let at = format!("/api/repository/{key}/branch/main/move/convert");
        let mut request = axum::http::Request::post(at)
            .body(axum::body::Body::empty())
            .unwrap();
        let client = super::ClientId("agent-peer-view-1".to_owned());
        request.extensions_mut().insert(client);
        let answer = tower::ServiceExt::oneshot(peer.router(), request).await;
        assert_eq!(answer.unwrap().status(), axum::http::StatusCode::FORBIDDEN);
        peer.sync().await;
        assert_eq!(stands(&peer.sync_state(), &key).await[..2], heads[..2]);
        assert_eq!(service.address.stored().await.unwrap(), stored);
        peer.close().await;
    }

    // Its profile too: the peer does not open, and says nothing was changed.
    lay_out_earlier(&state, &key, 2..3).await;
    let heads = stands(&state, &key).await;
    assert!(heads.iter().all(|(earlier, _)| *earlier), "{heads:?}");
    assert!(LocalPeer::open(root.clone()).await.is_err());
    assert_eq!(stands(&state, &key).await, heads);
    assert_eq!(service.address.stored().await.unwrap(), stored);

    // Asked for, the space is moved, and the service has it.
    let tonk = state.read().await.clone();
    let subject = sessions(&tonk, &key).await[0].handle().of().clone();
    library::convert_space(&subject);
    library::convert(sessions(&tonk, &key).await[2].handle());
    let mut asked = LocalPeer::open(root).await.expect("it opens");
    let written = asked.call("tonk_evaluate", &note("Rye")).await;
    written.expect("the peer writes");
    assert_ne!(service.address.stored().await.unwrap(), stored);
    asked.close().await;
    service.stop().await.unwrap();
}

/// Each account of a profile is asked for by itself: the button pressed for
/// one leaves the other, and lets no further one in.
#[dialog_common::test]
async fn the_button_is_of_one_account() {
    use dialog_reactor::ReactorError;
    use dialog_reactor::trial::{Asked, Build, helpers::as_of, takes};
    use dialog_varsig::Principal as _;

    let _trial = as_of(Build::Trial);
    let (state, service, key, _) = founder().await;
    lay_out_earlier(&state, &key, 2..3).await;
    let tonk = state.read().await.clone();
    let first = sessions(&tonk, &key).await.remove(2);
    let head = first.handle().revision().unwrap();

    let profile = tonk.reactor.profile_repository();
    let session = profile.branch("second").acquire(&tonk.operator).await;
    let session = session.unwrap();
    let second = session.handle();
    let reset = second.reset(head.clone()).perform(&tonk.operator).await;
    reset.unwrap();
    let other = dialog_credentials::Ed25519Signer::generate().await.unwrap();
    let address = dialog_remote_ucan::UcanAddress::new("http://127.0.0.1:9");
    let served = tonk_account::peer::connect(address.into(), other.did(), &tonk.operator).await;
    let upstream = served.unwrap().branch("main").open();
    let upstream = upstream.perform(&tonk.operator).await.unwrap();
    let followed = second.set_upstream(upstream).perform(&tonk.operator).await;
    followed.unwrap();
    let stood = second.revision();

    let held = async || {
        let branch = profile.branch("second");
        let synced = branch.may_sync(&tonk.operator).await;
        assert!(
            matches!(synced, Err(ReactorError::Held { .. })),
            "{synced:?}"
        );
        let opened = branch.migrate_once(&tonk.operator).await;
        assert!(
            matches!(opened, Err(ReactorError::Held { .. })),
            "{opened:?}"
        );
        let taken = takes(&library::Shipped, &Asked::of(second), &head);
        assert!(matches!(taken, Err(ReactorError::Held { .. })), "{taken:?}");
    };
    held().await;

    // The worker goes on from the press: with it ends what was asked for.
    let (app, _) = crate::api_router_from_state(state.clone());
    let repo = tonk.reactor.profile_key();
    let branch = &tonk.active_branch;
    let at = format!("/api/repository/{repo}/branch/{branch}/move/convert");
    let request = axum::http::Request::post(at).body(axum::body::Body::empty());
    let mut request = request.unwrap();
    request.extensions_mut().insert(super::OwnPage);
    let pressed = tower::ServiceExt::oneshot(app, request).await.unwrap();
    let answered = pressed.status();
    let said = axum::body::to_bytes(pressed.into_body(), usize::MAX).await;
    let said = String::from_utf8_lossy(&said.unwrap()).into_owned();
    assert!(answered.is_success(), "{answered}: {said}");
    let left = first.handle().needs_migration(&tonk.operator).await;
    assert!(!left.unwrap());

    held().await;
    assert_eq!(second.revision(), stood);
    service.stop().await.unwrap();
}

/// A worker of a release starts on an account of an earlier one that can't be
/// pulled, and serves its pages. It leaves the account as it is until its
/// person has asked and the server answers, and moves it then.
#[dialog_common::test]
async fn it_starts_while_the_account_it_has_to_move_is_out_of_reach() {
    let _release = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Release);
    let (state, service, key, _) = founder().await;
    let state = started_again(&state).await.expect("the worker starts");
    // The founder's drain gives way to one that another test runs.
    let tonk = state.read().await.clone();
    let (_, swept) = super::account_state::ensure_account_state_swept(&tonk).await;
    swept.expect("the account follows its server");
    lay_out_earlier(&state, &key, 2..3).await;
    let left = stands(&state, &key).await;
    assert!(left[2].0, "{left:?}");

    let reached = started_again(&state).await.expect("the worker starts");
    assert_eq!(stands(&reached, &key).await[2], left[2], "not by the start");
    // Where the server answers, it says that the account is moved there, and
    // this device goes along unasked.
    // Stopped, the service would still answer on the socket it has open.
    let nowhere = "http://127.0.0.1:9";
    follow(&reached, &key, &service.address.ucan_endpoint(), nowhere).await;
    let tonk = reached.read().await.clone();
    super::account_state::move_waiting_account(&tonk).await;
    let unasked = stands(&reached, &key).await;
    assert_eq!(unasked[2], left[2], "nor before its person asks");
    ask_for_account(&reached).await;
    let started = started_again(&state).await.expect("the worker starts");
    let tonk = started.read().await.clone();
    let left = stands(&started, &key).await;
    assert!(left[2].0, "{left:?}");
    let profile = tonk.reactor.profile_repository();
    let account = || profile.branch(&tonk.active_branch);
    let moved = account().migrate_once(&tonk.operator).await;
    assert!(
        matches!(moved, Err(dialog_reactor::ReactorError::Waits { .. })),
        "{moved:?}"
    );
    super::account_state::move_waiting_account(&tonk).await;
    assert_eq!(stands(&started, &key).await[2], left[2]);

    follow(&started, &key, nowhere, &service.address.ucan_endpoint()).await;
    super::account_state::move_waiting_account(&tonk).await;
    assert!(!stands(&started, &key).await[2].0, "the server answers");
    service.stop().await.unwrap();
}

/// The account's server takes the connection and never answers: a drain waits
/// for the account a while, and then syncs the spaces of the other server,
/// again and again, while one move of the account goes on.
#[dialog_common::test]
async fn it_syncs_the_spaces_while_the_account_s_server_never_answers() {
    let _release = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Release);
    let (state, service, key, _) = founder().await;
    let tonk = state.read().await.clone();
    let (_, swept) = super::account_state::ensure_account_state_swept(&tonk).await;
    swept.expect("the account follows its server");
    lay_out_earlier(&state, &key, 2..3).await;
    ask_for_account(&state).await;
    let endpoint = never_answers().await;
    follow(&state, &key, &service.address.ucan_endpoint(), &endpoint).await;
    let state = started_again(&state).await.expect("the worker starts");
    let left = stands(&state, &key).await;
    assert!(left[2].0, "{left:?}");

    for title in ["Oats", "Rye"] {
        let stored = stored_of(&service.address, &key).await;
        write(&state, &key, title).await.unwrap();
        let tonk = state.read().await.clone();
        let synced = async {
            // A drain gives way to one that another test runs.
            while tonk.sync_queue.is_dirty(&key) {
                drain_sync(&state).await;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        };
        let limit = std::time::Duration::from_secs(60);
        let synced = tokio::time::timeout(limit, synced).await;
        synced.expect("a drain comes to its end");
        assert_ne!(stored_of(&service.address, &key).await, stored);
    }
    assert_eq!(stands(&state, &key).await[2], left[2]);
    service.stop().await.unwrap();
}

/// A page that opens while the one before it tries is told what that try met.
/// It goes on trying itself, and each try takes its time, as the server never
/// answers.
#[dialog_common::test]
async fn it_says_what_the_page_before_it_met() {
    use super::query::{QueryTarget, move_when_reached};
    use std::time::Duration;

    let _release = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Release);
    let endpoint = never_answers().await;
    // One could be told by chance.
    let mut devices = Vec::new();
    for _ in 0..4 {
        let (state, service, key, _) = founder().await;
        let tonk = state.read().await.clone();
        let (_, swept) = super::account_state::ensure_account_state_swept(&tonk).await;
        swept.expect("the account follows its server");
        lay_out_earlier(&state, &key, 2..3).await;
        ask_for_account(&state).await;
        follow(&state, &key, &service.address.ucan_endpoint(), &endpoint).await;
        devices.push(started_again(&state).await.expect("the worker starts"));
        service.stop().await.unwrap();
    }
    let opens = async |state: &AppState| {
        let branch = state.read().await.active_branch.clone();
        let (page, frames) = tokio::sync::mpsc::unbounded_channel();
        let state = state.clone();
        tokio::spawn(async move {
            move_when_reached(&state, &QueryTarget::Profile { branch }, &page).await
        });
        frames
    };
    let mut pages = Vec::new();
    for state in &devices {
        let before = opens(state).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        pages.push(opens(state).await);
        tokio::time::sleep(Duration::from_secs(1)).await;
        drop(before);
    }
    // One try is over by then, and a second one is not.
    let limit = tokio::time::Instant::now() + Duration::from_secs(25);
    for (at, mut frames) in pages.into_iter().enumerate() {
        let mut said = serde_json::Value::Null;
        // The step that is tried comes first.
        while said.is_null() || said["step"].is_string() {
            let frame = tokio::time::timeout_at(limit, frames.recv()).await;
            let frame = frame.unwrap_or_else(|_| panic!("page {at} is told nothing"));
            said = serde_json::from_slice(&frame.unwrap()).unwrap();
        }
        assert_eq!(said["control"], "waits-for-connection");
    }
}

/// Have the account of `state` moved, as its person asks on the screen for it.
async fn ask_for_account(state: &AppState) {
    let tonk = state.read().await.clone();
    let profile = tonk.reactor.profile_repository();
    let main = profile.branch(&tonk.active_branch);
    let main = main.acquire(&tonk.operator).await.expect("it opens");
    super::library::convert(main.handle());
}

/// A server that takes every connection and never answers.
async fn never_answers() -> String {
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", silent.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((asked, _)) = silent.accept().await {
            held.push(asked);
        }
    });
    endpoint
}

/// Have the account of `state` synced with the service at `to` and no longer
/// with the one at `from`.
async fn follow(state: &AppState, key: &str, from: &str, to: &str) {
    let tonk = state.read().await.clone();
    let account = &sessions(&tonk, key).await[2];
    let root = super::identity::local_root(&tonk).await.expect("signed in");
    let at = async |endpoint: &str| {
        let address = dialog_remote_ucan::UcanAddress::new(endpoint);
        let subject = root.root_did.clone();
        let served = tonk_account::peer::connect(address.into(), subject, &tonk.operator).await;
        let main = served.expect("recorded").branch(tonk_account::MAIN_BRANCH);
        main.open().perform(&tonk.operator).await.expect("it opens")
    };
    let left = account.handle().unset_upstream(at(from).await);
    left.perform(&tonk.operator).await.expect("left");
    let followed = account.handle().set_upstream(at(to).await);
    followed.perform(&tonk.operator).await.expect("followed");
}
