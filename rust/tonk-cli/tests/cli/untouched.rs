//! While 0.6 is tried out, this program moves nothing an earlier release
//! wrote, unless its person set the switch, and pushes nothing of it.

use anyhow::{Context as _, Result};
use dialog_capability::identity::Fields;
use dialog_effects::authority::Attest;
use dialog_repository::{Branch, Repository, Revision};
use tonk_access_service::helpers::AccessServiceAddress;
use tonk_cli::site::{SiteConfig, TonkSite};
use tonk_cli::{account_state, eval, sync};

use crate::common::{AccountFixture, TestSite};

async fn write(site: &TonkSite, title: &str) -> Result<(), eval::EvalError> {
    let document = format!(
        "(concept :note/title :the com.example.note/title :as text)\n\
         (assert (id:note :note/title \"{title}\"))"
    );
    let source = eval::Source::Inline(document);
    let written = eval::run_against_site(site, source, eval::Options::default()).await;
    written.map(|_| ())
}

/// Whether `branch` is in an earlier layout, and its head.
async fn stands(branch: &Branch, site: &TonkSite) -> Result<(bool, Option<Revision>)> {
    let earlier = branch.needs_migration(&site.operator).await?;
    Ok((earlier, branch.revision()))
}

/// Leave `branch` as an earlier release did: in its layout, under a head
/// minted in its format.
async fn lay_out_earlier(branch: &Branch, site: &TonkSite) -> Result<()> {
    let peer = site.operator.inner();
    branch.rekey_storage(0).perform(peer).await?;
    let mut head = branch.revision().context("a head")?;
    head.format = Fields::at_level(0);
    head.signature = Attest::new(head.payload()).perform(peer).await?;
    branch.reset(head).perform(peer).await?;
    Ok(())
}

async fn account(fixture: &AccountFixture) -> Result<Branch> {
    let branch = account_state::open_account_branch_in(
        &fixture.profile,
        fixture.pre_account_site.operator.inner(),
        &fixture.store,
    );
    branch.await?.context("the account is there")
}

/// Every command there is opens its site, which opens the profile and so the
/// account. The heads of the space and of the account, and everything the
/// service stores, are what they were after each was refused, also where a
/// commit was not pushed yet. With the switch set they are moved and pushed,
/// which is how the comparison is known to notice it.
#[dialog_common::test]
async fn it_leaves_a_space_and_an_account_of_an_earlier_release(
    env: AccessServiceAddress,
) -> Result<()> {
    let remote = format!("{}/", env.access_service_url.trim_end_matches('/'));
    let fixture = AccountFixture::with_account_remote(&remote).await?;
    fixture.activate_with(&env).await?;
    let config = SiteConfig {
        require_account: true,
        ..fixture.config.clone()
    };
    let root = fixture.tmp.path().join("held");
    let site = TonkSite::init_at_with(&root, config.clone()).await?;
    tonk_cli::remote::add(
        &site,
        "origin",
        &env.access_service_url,
        Some(site.repository.did()),
    )
    .await?;
    tonk_cli::remote::set_upstream(&site, "origin").await?;
    env.provision_subject(site.repository.did().as_str())
        .await?;
    write(&site, "Milk").await?;
    sync::push(&site).await?;
    let swept = async || {
        account_state::ensure_with_operator_and_store(
            &fixture.profile,
            fixture.operator().await?,
            fixture.store.clone(),
        )
        .await
    };
    let first = swept().await?;
    assert_eq!(first.warning, None, "the account syncs");
    // Neither is pushed yet: a sync has something to push.
    write(&site, "Oats").await?;
    let (_, chain) = fixture.space_chain(78).await?;
    let retained = account_state::retain_space_delegation(
        &fixture.profile,
        fixture.pre_account_site.operator.inner(),
        &chain,
    );
    assert!(retained.await?, "the account has a new record");

    // The space alone.
    let main = site.branch().await?.handle().clone();
    lay_out_earlier(&main, &site).await?;
    let head = stands(&main, &site).await?;
    assert!(head.0, "an earlier release wrote it");
    let stored = env.stored().await?;
    assert!(!stored.is_empty(), "the space is on the service");
    let refused = write(&site, "Tea").await.expect_err("it is held");
    assert!(
        format!("{refused:?}").contains("an earlier tonk wrote this"),
        "{refused:?}"
    );
    assert!(sync::push(&site).await.is_err());
    assert!(sync::pull(&site).await.is_err());
    let refused = TonkSite::open_with(&root, config.clone()).await;
    let refused = format!("{:#}", refused.err().context("it is held")?);
    assert!(
        refused.contains(dialog_reactor::trial::CONVERT),
        "{refused}"
    );
    let main = site.repository.branch("main").open();
    let main = main.perform(&site.operator).await?;
    assert_eq!(stands(&main, &site).await?, head);
    assert_eq!(env.stored().await?, stored);

    // The account too.
    let of_account = account(&fixture).await?;
    lay_out_earlier(&of_account, &site).await?;
    let account_head = stands(&of_account, &site).await?;
    assert!(account_head.0, "an earlier release wrote it");
    let refused = TonkSite::open_with(&root, config.clone()).await;
    let refused = format!("{:#}", refused.err().context("it is held")?);
    assert!(
        refused.contains(dialog_reactor::trial::CONVERT),
        "{refused}"
    );
    // Nor by one that had opened its profile before.
    let refused = swept().await.err().context("it is held")?;
    let refused = format!("{refused:#}");
    assert!(
        refused.contains(dialog_reactor::trial::CONVERT),
        "{refused}"
    );
    let of_account = Repository::from(of_account.of().clone())
        .branch(of_account.name())
        .open()
        .perform(&site.operator)
        .await?;
    assert_eq!(stands(&of_account, &site).await?, account_head);
    assert_eq!(env.stored().await?, stored);

    // Asked for.
    let moved = async {
        let site = TonkSite::open_with(&root, config).await?;
        write(&site, "Tea").await?;
        sync::push(&site).await?;
        stands(site.branch().await?.handle(), &site).await
    };
    let moved = tonk_cli::trial::converting(moved).await?;
    assert!(!moved.0, "it is of this release now");
    assert_ne!(env.stored().await?, stored);
    Ok(())
}

async fn meta_of(site: &TonkSite) -> Result<Branch> {
    let meta = site.repository.branch(tonk_cli::remote::META_BRANCH).open();
    Ok(meta.perform(&site.operator).await?)
}

/// What a space records on this device alone is moved once the space is,
/// without the switch, so that an invitation and a write need no second yes.
/// Not before: while the space is held, neither changes.
#[dialog_common::test]
async fn it_moves_what_stays_on_the_device_once_the_space_is_moved() -> Result<()> {
    let test = TestSite::new().await?;
    write(&test.site, "Milk").await?;
    tonk_cli::invite::mint(&test.site, None, None).await?;
    let main = test.site.branch().await?.handle().clone();
    let current = main.revision().context("a head")?;
    lay_out_earlier(&meta_of(&test.site).await?, &test.site).await?;
    lay_out_earlier(&main, &test.site).await?;
    let held = stands(&meta_of(&test.site).await?, &test.site).await?;
    assert!(held.0, "an earlier release wrote it");
    assert!(write(&test.site, "Tea").await.is_err(), "the space is held");
    assert_eq!(stands(&meta_of(&test.site).await?, &test.site).await?, held);

    tonk_cli::trial::converting(async {
        let main = test.site.repository.branch("main").open();
        let main = main.perform(&test.site.operator).await?;
        dialog_reactor::migrate(&main, &tonk_cli::trial::Shipped, &test.site.operator).await?;
        assert_ne!(main.revision(), Some(current));
        anyhow::Ok(())
    })
    .await?;
    assert_eq!(stands(&meta_of(&test.site).await?, &test.site).await?, held);

    let site = TonkSite::open_with(&test.site.root, test.config.clone()).await?;
    write(&site, "Tea").await?;
    assert!(!stands(&meta_of(&site).await?, &site).await?.0);
    tonk_cli::invite::mint(&site, None, None).await?;
    Ok(())
}
