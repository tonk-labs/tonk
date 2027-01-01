//! A space that is watched is still sent.
//!
//! The drain leaves a watched space to its watch, which says when there is
//! something to pull. What there is to push is told by a mark that a commit
//! makes, that a space just connected never had, and that ends with the
//! worker. They run natively, where the service is.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
};
use tonk_access_service::helpers::AccessServiceAddress;

use super::account_state::tests::ready_account_state;
use super::evaluate::evaluate_body;
use super::repository::{create_space_inner, enable_sync_for_repository, enable_sync_inner};
use super::sync::{has_unsent, owes_a_push};
use super::{AppState, drain_sync};

const NOTE: &str = "concept!: &note\n  description: A note\n  with:\n    title:\n      description: The title of the note\n      the: xyz.tonk.test/note-title\n      as: text\n";

/// Write the note `title`, having the worker push it when it syncs next.
async fn write(state: &AppState, key: &str, title: &str) -> Result<(), String> {
    let tonk = state.read().await.clone();
    let document = format!("{NOTE}\nnote!: &note-1\n  title: \"{title}\"\n");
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

/// The same installation as `state`, as a worker that starts finds it.
async fn started_again(state: &AppState) -> Result<AppState, crate::TonkWorkerError> {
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

/// The state of `main` of the space `key`, opened as a page opens it.
async fn main_of(state: &AppState, key: &str) -> Arc<dialog_reactor::BranchState> {
    let tonk = state.read().await.clone();
    let space = tonk.reactor.repository(key);
    let session = space.branch("main").acquire(&tonk.operator).await;
    session.expect("it opens").state.clone()
}

/// Whether `main` of the space `key` holds what its service was not sent.
async fn unsent(state: &AppState, key: &str) -> bool {
    let main = main_of(state, key).await;
    let operator = state.read().await.operator.clone();
    has_unsent(&main.branch, &operator).await
}

/// Drain until what `service` stores of `key` is no longer `before`. A
/// drain gives way to one that is running, which can be another test's.
async fn drains_beyond(
    state: &AppState,
    service: &AccessServiceAddress,
    key: &str,
    before: &[(String, String)],
) -> bool {
    // As long as those of the whole suite can keep it, on a busy machine.
    for _ in 0..600 {
        drain_sync(state).await;
        if stored_of(service, key).await != before {
            return true;
        }
        dialog_common::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

/// A space is connected to its service after it is made. Its watch can be
/// up before a drain first looks at it, and it has to be sent all the same:
/// until it is, it is on this device alone, and a link to it opens nothing.
/// B-11.
#[dialog_common::test]
async fn a_new_space_that_is_watched_is_still_sent() {
    let (tonk, service, _root, remote) = ready_account_state(None).await;
    let state: AppState = Arc::new(crate::StateLock::new(tonk));
    let key = create_space_inner(&state, "Garden", None).await.unwrap();
    enable_sync_inner(&state, &key, &remote).await.unwrap();
    assert!(stored_of(&service.address, &key).await.is_empty());

    main_of(&state, &key).await;
    state.read().await.sync_queue.watched(&key);
    assert!(
        drains_beyond(&state, &service.address, &key, &[]).await,
        "the space is on the service"
    );
    assert!(!unsent(&state, &key).await, "nothing is left to send");
    service.stop().await.unwrap();
}

/// How many invocations `service` has answered.
async fn answered(service: &AccessServiceAddress) -> u64 {
    let url = format!(
        "{}/_test/ingest",
        service.access_service_url.trim_end_matches('/')
    );
    let counted = reqwest::get(url).await.expect("the service answers");
    let counted: serde_json::Value = counted.json().await.expect("it answers JSON");
    counted["invocations"].as_u64().expect("it counts them")
}

/// The drain finds a space unsent while the space's own loop is sending it.
/// It waits for the loop, and then asks the service for nothing.
#[dialog_common::test]
async fn a_space_sent_while_the_drain_waited_is_not_synced_again() {
    let (tonk, service, _root, remote) = ready_account_state(None).await;
    let state: AppState = Arc::new(crate::StateLock::new(tonk));
    let key = create_space_inner(&state, "Garden", None).await.unwrap();
    enable_sync_inner(&state, &key, &remote).await.unwrap();
    main_of(&state, &key).await;
    let tonk = state.read().await.clone();
    assert!(owes_a_push(&tonk, &key).await);

    let listed = Some(tonk.sync_queue.synced(&key));
    let syncing = tonk.sync_queue.syncing(&key);
    let sent = async {
        let _syncing = syncing.lock().await;
        super::sync_repository(&state, &key).await.unwrap();
        answered(&service.address).await
    };
    let swept = super::sync::sweep_space(&state, &key, listed);
    let (before, swept) = futures_util::join!(sent, swept);
    swept.unwrap();
    assert!(!unsent(&state, &key).await);
    assert_eq!(answered(&service.address).await, before);

    // Listed after that sync, or marked, it is synced all the same.
    let listed = Some(tonk.sync_queue.synced(&key));
    for seen in [listed, None] {
        let before = answered(&service.address).await;
        let swept = super::sync::sweep_space(&state, &key, seen).await;
        swept.unwrap();
        assert!(answered(&service.address).await > before);
    }
    service.stop().await.unwrap();
}

/// A space that a worker connected and never sent, as those before the drain
/// asked what a watched space holds could be left. The next worker sends it
/// once it is open, with no edit made to it.
#[dialog_common::test]
async fn a_space_left_on_its_device_is_sent_by_the_next_worker() {
    let (tonk, service, _root, remote) = ready_account_state(None).await;
    let state: AppState = Arc::new(crate::StateLock::new(tonk));
    let key = create_space_inner(&state, "Garden", None).await.unwrap();
    enable_sync_inner(&state, &key, &remote).await.unwrap();

    let state = started_again(&state).await.expect("the worker starts");
    assert!(unsent(&state, &key).await);
    assert!(stored_of(&service.address, &key).await.is_empty());
    state.read().await.sync_queue.watched(&key);
    assert!(
        drains_beyond(&state, &service.address, &key, &[]).await,
        "the space is on the service"
    );
    assert!(!unsent(&state, &key).await, "nothing is left to send");
    service.stop().await.unwrap();
}

/// The mark of an edit ends with the worker it was made in. The next one
/// sends the edit, with no other made.
#[dialog_common::test]
async fn an_edit_the_worker_did_not_live_to_send_is_still_sent() {
    let (tonk, service, _root, remote) = ready_account_state(None).await;
    let state: AppState = Arc::new(crate::StateLock::new(tonk));
    let key = create_space_inner(&state, "Garden", None).await.unwrap();
    enable_sync_inner(&state, &key, &remote).await.unwrap();
    super::sync_repository(&state, &key).await.unwrap();
    assert!(!unsent(&state, &key).await);

    write(&state, &key, "Milk").await.unwrap();
    let before = stored_of(&service.address, &key).await;
    let state = started_again(&state).await.expect("the worker starts");
    assert!(unsent(&state, &key).await);
    state.read().await.sync_queue.watched(&key);
    assert!(
        drains_beyond(&state, &service.address, &key, &before).await,
        "the edit is on the service"
    );
    assert!(!unsent(&state, &key).await, "nothing is left to send");
    service.stop().await.unwrap();
}

/// The link a founder makes to the space `key` for a guest of `role`.
async fn link_to(state: &AppState, key: &str, role: &str) -> String {
    let origin = crate::axum::RequestOrigin::parse("https://local.example/");
    let Json(invited) = super::create_invite::create_invite(
        State(state.clone()),
        Path(key.to_owned()),
        Extension(origin.unwrap_or_else(|_| panic!("the origin parses"))),
        axum::body::Bytes::from(format!(r#"{{"role":"{role}"}}"#)),
    )
    .await
    .expect("the founder invites");
    invited.url().to_string()
}

/// A guest who may only read can still write on its own device, which it may
/// not send. That is refused once, not at every drain, and asked again when
/// the guest's head is another or the guest is let in to write.
#[dialog_common::test]
async fn a_guest_who_may_only_read_is_refused_once() {
    let (tonk, service, _root, remote) = ready_account_state(None).await;
    let state: AppState = Arc::new(crate::StateLock::new(tonk));
    let key = create_space_inner(&state, "Garden", None).await.unwrap();
    enable_sync_inner(&state, &key, &remote).await.unwrap();
    super::sync_repository(&state, &key).await.unwrap();
    let to_read = link_to(&state, &key, "read").await;
    let to_write = link_to(&state, &key, "write").await;

    let guest = super::command::tests::native::test_state().await;
    let join = async |link: &str| {
        let tonk = guest.read().await.clone();
        super::join::join_invite(&tonk, link)
            .await
            .expect("it joins");
    };
    join(&to_read).await;
    write(&guest, &key, "Milk").await.unwrap();
    assert!(unsent(&guest, &key).await);
    let owes = async || owes_a_push(&guest.read().await.clone(), &key).await;
    assert!(owes().await, "nobody has refused it yet");

    let refused = super::sync_repository(&guest, &key).await;
    assert!(refused.is_err(), "the guest may not write");
    assert!(unsent(&guest, &key).await);
    assert!(!owes().await, "the same head is not sent again");

    write(&guest, &key, "Oats").await.unwrap();
    assert!(owes().await, "another head is");
    let refused = super::sync_repository(&guest, &key).await;
    assert!(refused.is_err(), "the guest may still not write");
    assert!(!owes().await);

    let before = stored_of(&service.address, &key).await;
    join(&to_write).await;
    assert!(owes().await, "a guest let in to write sends what it holds");
    assert!(
        drains_beyond(&guest, &service.address, &key, &before).await,
        "the guest's edit is on the service"
    );
    assert!(!unsent(&guest, &key).await, "nothing is left to send");
    service.stop().await.unwrap();
}

/// Whichever way a guest is let in again, by a link it follows or by one the
/// browser approved for a tool, what it was refused before is asked again.
#[dialog_common::test]
async fn a_refusal_ends_with_either_way_of_joining() {
    let (tonk, service, _root, remote) = ready_account_state(None).await;
    let state: AppState = Arc::new(crate::StateLock::new(tonk));
    let key = create_space_inner(&state, "Garden", None).await.unwrap();
    enable_sync_inner(&state, &key, &remote).await.unwrap();
    super::sync_repository(&state, &key).await.unwrap();
    let to_read = link_to(&state, &key, "read").await;
    let to_write = link_to(&state, &key, "write").await;
    let subject = super::adopt::space_subject(&key).expect("a space's key names it");

    for approved in [false, true] {
        let guest = super::command::tests::native::test_state().await;
        let tonk = guest.read().await.clone();
        let joined = super::join::join_invite(&tonk, &to_read).await;
        joined.expect("it joins to read");
        write(&guest, &key, "Milk").await.unwrap();
        let refused = super::sync_repository(&guest, &key).await;
        assert!(refused.is_err(), "the guest may not write");
        let head = main_of(&guest, &key).await.branch.revision();
        let is_refused = || {
            let now = super::sync::now_millis();
            tonk.sync_queue.is_refused(&key, head.as_ref(), now)
        };
        assert!(is_refused());

        if approved {
            let link = super::join::join_for_local_space_link(&tonk, &to_write, &subject);
            link.await.expect("it joins to write");
        } else {
            let joined = super::join::join_invite(&tonk, &to_write).await;
            joined.expect("it joins to write");
        }
        assert!(!is_refused(), "approved for a tool: {approved}");
    }
    service.stop().await.unwrap();
}

/// A space the service refused as not provisioned is sent once it is
/// provisioned, also where its watch comes up before a drain looks at it.
#[dialog_common::test]
async fn a_space_provisioned_after_it_was_refused_is_still_sent() {
    let (tonk, service, _root, remote) = ready_account_state(None).await;
    let state: AppState = Arc::new(crate::StateLock::new(tonk));
    let key = create_space_inner(&state, "Garden", None).await.unwrap();
    // As where the call that provisions it does not get through.
    let tonk = state.read().await.clone();
    enable_sync_for_repository(&tonk, &key, &remote, false)
        .await
        .unwrap();
    main_of(&state, &key).await;
    let refused = super::sync_repository(&state, &key).await;
    assert!(refused.is_err(), "nobody provides the space yet");
    assert!(!owes_a_push(&tonk, &key).await);

    let subject = super::adopt::space_subject(&key).expect("a space's key names it");
    super::repository::provision_space_consumer(&tonk, &subject)
        .await
        .unwrap();
    tonk.sync_queue.watched(&key);
    assert!(
        drains_beyond(&state, &service.address, &key, &[]).await,
        "the space is on the service"
    );
    service.stop().await.unwrap();
}
