//! A person's own profile, written by an earlier release, as a build that
//! takes its place at the same address finds it: a release moves it and
//! starts, and a trial leaves it and does not.

use std::sync::Arc;

use dialog_reactor::trial::Build;
use dialog_reactor::trial::helpers::as_of;

use super::AppState;
use crate::worker::boot_state;

#[cfg(target_arch = "wasm32")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_service_worker);

/// A worker with a profile.
async fn installed() -> AppState {
    #[cfg(not(target_arch = "wasm32"))]
    let state = super::command::tests::native::test_state().await;
    #[cfg(target_arch = "wasm32")]
    let state = Arc::new(crate::StateLock::new(
        crate::helpers::state::test_state_without_root().await,
    ));
    state
}

/// The installation of `state`, as a worker that starts finds it.
async fn started(state: &AppState) -> Result<AppState, crate::TonkWorkerError> {
    let (name, registry) = {
        let tonk = state.read().await;
        (tonk.profile_name.clone(), tonk.registry.clone())
    };
    let storage = registry.storage().await?;
    let profile = registry.open_profile(&storage, &name).await?;
    let tonk = boot_state(storage, name, profile, registry).await?;
    Ok(Arc::new(crate::StateLock::new(tonk)))
}

#[dialog_common::test]
async fn it_starts_on_a_profile_of_an_earlier_release_once_it_is_released() {
    let state = installed().await;
    let state = {
        let _release = as_of(Build::Release);
        started(&state).await.expect("a first start")
    };
    let tonk = state.read().await.clone();
    let profile = tonk.reactor.profile_repository().branch("main");
    let main = profile.acquire(&tonk.operator).await.unwrap();
    let main = main.handle();
    let disowned = tonk_migration::helpers::disown(main, &tonk.operator).await;
    disowned.expect("nothing says that it is of this release");
    let laid_out = main.rekey_storage(0).perform(&tonk.operator).await;
    laid_out.expect("the profile is laid out the earlier way");
    let head = main.revision();

    let trial = as_of(Build::Trial);
    let refused = started(&state).await.err().expect("a trial does not start");
    let refused = refused.to_string();
    assert!(refused.contains("this build is a trial"), "{refused}");
    main.refresh(&tonk.operator).await.unwrap();
    assert_eq!(main.revision(), head, "nothing was changed");
    drop(trial);

    let release = as_of(Build::Release);
    started(&state).await.expect("a release starts");
    main.refresh(&tonk.operator).await.unwrap();
    assert!(!main.needs_migration(&tonk.operator).await.unwrap());
    drop(release);

    // What was moved is of this release, so a trial starts on it as well.
    let _trial = as_of(Build::Trial);
    started(&state).await.expect("it starts again");
}
