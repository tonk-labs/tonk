//! While 0.6 is tried out, a build made with no switch moves nothing an
//! earlier release wrote and pushes nothing of it: neither the worker nor
//! the agent peer, which is a worker of its own.
//!
//! Each test compares the heads of the replica's branches and everything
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
use tonk_schema::prelude::DidExt as _;

use super::account_state::tests::ready_account_state;
use super::evaluate::evaluate_body;
use super::repository::{create_space_inner, enable_sync_inner};
use super::{AppState, drain_sync, library, sync_repository};
use crate::TonkState;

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
async fn stands(state: &AppState, key: &str) -> Vec<(bool, Option<Revision>)> {
    let tonk = state.read().await.clone();
    let mut stands = Vec::new();
    for session in sessions(&tonk, key).await {
        let branch = session.handle();
        let earlier = branch.needs_migration(&tonk.operator).await.unwrap();
        stands.push((earlier, branch.revision()));
    }
    stands
}

/// Lay out the branches `which` of [`sessions`] as an earlier release did.
async fn lay_out_earlier(state: &AppState, key: &str, which: std::ops::Range<usize>) {
    let tonk = state.read().await.clone();
    for session in &sessions(&tonk, key).await[which] {
        let earlier = session.handle().rekey_storage(0);
        earlier.perform(&tonk.operator).await.expect("laid out");
    }
}

/// Write the note `title`, having the worker push it when it syncs next.
async fn write(state: &AppState, key: &str, title: &str) -> Result<(), String> {
    let tonk = state.read().await.clone();
    let document = format!("{NOTE}\n(assert (id:note :note/title \"{title}\"))");
    let written = evaluate_body(&tonk, key, "main", document, true).await;
    tonk.sync_queue.mark_dirty(key, 0.0);
    written.map(|_| ()).map_err(|error| error.to_string())
}

/// What `service` stores of the space `key`.
async fn stored_of(service: &AccessServiceAddress, key: &str) -> Vec<(String, String)> {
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

/// The same installation as `state`, as a worker that starts finds it.
async fn started_again(state: &AppState) -> Result<AppState, crate::TonkWorkerError> {
    let tonk = state.read().await.clone();
    let name = tonk.profile_name.clone();
    let directory = tonk.registry.space_location(&name).directory;
    let registry = crate::device::Registry::new(name.clone(), directory);
    let storage = registry.storage().await?;
    let profile = registry.open_profile(&storage, &name).await?;
    let tonk = crate::worker::boot_state(storage, name, profile, registry).await?;
    Ok(Arc::new(crate::StateLock::new(tonk)))
}

#[dialog_common::test]
async fn the_worker_leaves_a_space_and_an_account_of_an_earlier_release() {
    let (state, service, key, _) = founder().await;
    // Not pushed yet: a worker that syncs has something to push.
    write(&state, &key, "Oats").await.unwrap();

    lay_out_earlier(&state, &key, 0..2).await;
    let heads = stands(&state, &key).await;
    let stored = stored_of(&service.address, &key).await;
    assert!(!stored.is_empty(), "the space is on the service");
    assert!(heads[0].0 && heads[1].0 && !heads[2].0, "{heads:?}");

    // The space alone, by the worker that runs and by one that starts.
    let again = started_again(&state).await.expect("the worker starts");
    for worker in [&state, &again] {
        let refused = write(worker, &key, "Tea").await.unwrap_err();
        assert!(refused.contains("an earlier tonk wrote this"), "{refused}");
        let _ = sync_repository(worker, &key).await;
        drain_sync(worker).await;
        assert_eq!(stands(worker, &key).await[..2], heads[..2]);
        assert_eq!(stored_of(&service.address, &key).await, stored);
    }

    // The account too, with a commit of its own that is not pushed.
    lay_out_earlier(&state, &key, 2..3).await;
    let heads = stands(&state, &key).await;
    let stored = service.address.stored().await.unwrap();
    assert!(heads.iter().all(|(earlier, _)| *earlier), "{heads:?}");
    let account = state.read().await.profile.did();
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

    // Asked for, both are moved, and the service has them.
    let space = state.read().await.reactor.repository(&key);
    let space = space.branch("main");
    let space = space
        .acquire(&state.read().await.operator)
        .await
        .unwrap()
        .handle()
        .of()
        .clone();
    library::convert(&space);
    library::convert(&account);
    let asked = started_again(&state).await.expect("the worker starts");
    write(&asked, &key, "Tea").await.unwrap();
    sync_repository(&asked, &key).await.unwrap();
    drain_sync(&asked).await;
    assert!(
        stands(&asked, &key)
            .await
            .iter()
            .all(|(earlier, _)| !earlier)
    );
    assert_ne!(service.address.stored().await.unwrap(), stored);
    service.stop().await.unwrap();
}

#[cfg(feature = "native-host")]
#[dialog_common::test]
async fn the_agent_peer_leaves_a_space_and_a_profile_of_an_earlier_release() {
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
            refused.expect_err("the space is held");
        }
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
    library::convert(&subject);
    library::convert(&tonk.profile.did());
    let mut asked = LocalPeer::open(root).await.expect("it opens");
    let written = asked.call("tonk_evaluate", &note("Rye")).await;
    written.expect("the peer writes");
    assert_ne!(service.address.stored().await.unwrap(), stored);
    asked.close().await;
    service.stop().await.unwrap();
}
