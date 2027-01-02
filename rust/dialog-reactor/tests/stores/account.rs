//! Writes the store of `account.json.zst`: add it to 0.9.5's
//! `tonk-cli/tests/cli/account_authority.rs`, import `dialog_varsig::Principal`,
//! and run it with `--features integration-tests` and `OUT` set. The packed
//! store is `_profile/did:key:…` of `OUT` as `moved/`, as `garden.json.zst` of
//! tonk-migration is. The account is made up and its service is gone.

#[dialog_common::test]
async fn it_writes_an_account(env: AccessServiceAddress) -> Result<()> {
    let remote = format!("{}/", env.access_service_url.trim_end_matches('/'));
    let fixture = common::AccountFixture::with_account_remote(&remote).await?;
    fixture.activate_with(&env).await?;
    let site = TonkSite::init_at_with(&fixture.tmp.path().join("garden"), account_config(&fixture))
        .await?;
    configure_upstream(&site, &env.access_service_url).await?;
    env.provision_subject(site.repository.did().as_str())
        .await?;
    tonk_cli::sync::push(&site).await?;
    fixture
        .record_directory_space(9, Some("Orchard"), Some(&remote))
        .await?;
    let operator = fixture.operator().await?;
    tonk_cli::account_state::ensure_with_operator_and_store(
        &fixture.profile,
        operator,
        fixture.store.clone(),
    )
    .await?;
    let out = std::env::var("OUT")?;
    let done = std::process::Command::new("cp")
        .arg("-r")
        .arg(fixture.tmp.path())
        .arg(out)
        .status()?;
    anyhow::ensure!(done.success());
    Ok(())
}
