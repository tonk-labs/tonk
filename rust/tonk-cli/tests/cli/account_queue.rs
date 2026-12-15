//! DATA-14: the account repository's writers take turns per branch, like a
//! space's. Mounting the account writes its branch (the replica stamp), and
//! every command with an account mounts it, so two commands at once must not
//! both write it. Another process's turn is stood in for by a second open
//! file description on the same lock file: `flock` excludes those as it does
//! processes, and tasks in one process share a turn.

use std::time::Duration;

use anyhow::Result;

use crate::common;

#[tokio::test]
async fn it_waits_for_the_account_branch_while_another_process_writes_it() -> Result<()> {
    let fixture = common::AccountFixture::new().await?;
    // Mount once to learn which local branch this account lives on.
    let branch = fixture.account_branch().await?;
    let path = tonk_cli::queue::repository_lock_path(
        fixture.store.root(),
        fixture.profile.did().as_ref(),
        branch.name(),
    );
    let other = std::fs::OpenOptions::new().write(true).open(&path)?;
    other.lock()?;

    assert!(
        tokio::time::timeout(Duration::from_millis(500), fixture.account_branch())
            .await
            .is_err(),
        "mounting the account must wait while another process holds its branch"
    );

    drop(other);
    tokio::time::timeout(Duration::from_secs(10), fixture.account_branch())
        .await
        .expect("mounting goes ahead once the branch is free")?;
    Ok(())
}
