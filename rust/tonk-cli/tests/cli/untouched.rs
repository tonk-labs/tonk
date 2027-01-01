//! While 0.6 is tried out, this program moves nothing an earlier release
//! wrote, unless its person set the switch, and pushes nothing of it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use dialog_capability::identity::Fields;
use dialog_corpus::Selector;
use dialog_effects::authority::Attest;
use dialog_repository::{Branch, Repository, Revision};
use futures_util::TryStreamExt as _;
use tonk_access_service::helpers::AccessServiceAddress;
use tonk_cli::site::{SiteConfig, TonkSite};
use tonk_cli::{account_state, eval, sync};
use tonk_migration::helpers::strip;

use crate::common::{AccountFixture, TestSite, isolated_config};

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

/// Leave `branch` as an earlier release did.
async fn lay_out_earlier(branch: &Branch, site: &TonkSite) -> Result<()> {
    tonk_migration::helpers::disown(branch, site.operator.inner()).await?;
    lay_back(branch, site).await
}

/// Lay `branch` out as an earlier release did, under a head minted in its
/// format, with what it holds as it is.
async fn lay_back(branch: &Branch, site: &TonkSite) -> Result<()> {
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

/// A space of this release stays open where a device brings its branches back
/// in the layout of an earlier one, with nothing asked: it opens, saves, and
/// what is pushed puts it right for everyone. So it does on a device that has
/// not seen the space before, where its concepts were taken away too.
#[dialog_common::test]
async fn it_opens_a_space_that_was_brought_back_in_an_earlier_layout(
    env: AccessServiceAddress,
) -> Result<()> {
    let remote = format!("{}/", env.access_service_url.trim_end_matches('/'));
    let fixture = AccountFixture::with_account_remote(&remote).await?;
    fixture.activate_with(&env).await?;
    let config = SiteConfig {
        require_account: true,
        ..fixture.config.clone()
    };
    let root = fixture.tmp.path().join("brought");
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
    sync::pull(&site).await?;

    let branch = async |name: &str| {
        let branch = site.repository.branch(name).open();
        branch.perform(&site.operator).await
    };
    let names = ["main", tonk_cli::remote::META_BRANCH];
    for taken in [&[][..], &["xyz.tonk.migration", "dialog.concept"]] {
        for name in names {
            let branch = branch(name).await?;
            if !taken.is_empty() {
                strip(&branch, taken, site.operator.inner()).await?;
            }
            lay_back(&branch, &site).await?;
            assert!(stands(&branch, &site).await?.0, "{name} is laid out so");
        }
        let site = TonkSite::open_with(&root, config.clone()).await?;
        write(&site, "Tea").await?;
        sync::push(&site).await?;
        sync::pull(&site).await?;
        // This writes to the branch beside `main`, which nothing pushes.
        tonk_cli::remote::set_upstream(&site, "origin").await?;
        for name in names {
            let branch = branch(name).await?;
            assert!(!stands(&branch, &site).await?.0, "{name} is put right");
        }
    }
    Ok(())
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
    let _trial = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Trial);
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
    let _trial = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Trial);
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

/// A release opens a space of the earlier one to read it, and moves it once
/// its person asks with `tonk migrate space`, which says how far that came.
#[dialog_common::test]
async fn it_reads_a_space_of_an_earlier_release_until_it_is_asked_to_move_it() -> Result<()> {
    let _release = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Release);
    let test = TestSite::new().await?;
    write(&test.site, "Milk").await?;
    let main = test.site.branch().await?.handle().clone();
    lay_out_earlier(&main, &test.site).await?;
    let held = stands(&main, &test.site).await?;
    assert!(held.0, "an earlier release wrote it");

    let site = TonkSite::open_with(&test.site.root, test.config.clone()).await?;
    for _ in 0..2 {
        let refused = write(&site, "Tea").await.expect_err("it is only read");
        let refused = format!("{refused:?}");
        assert!(refused.contains("tonk migrate space"), "{refused}");
        let read = site.branch_to_read().await?;
        assert_ne!(read.handle().name(), "main", "it is read beside");
        assert!(read.handle().revision().is_some());
    }
    assert_eq!(stands(&main, &test.site).await?, held, "it is as it was");

    let steps = std::cell::RefCell::new(Vec::new());
    let say = |step: &str| steps.borrow_mut().push(step.to_owned());
    let moved = tonk_cli::trial::converting(tonk_cli::migrate::space(&site, say)).await?;
    assert!(moved);
    assert_eq!(steps.take(), ["main: converting it on this device"]);
    let again = tonk_cli::migrate::space(&site, |_| ()).await?;
    assert!(!again, "once");
    write(&site, "Tea").await?;
    Ok(())
}

/// The profile tonk 0.9.5 makes for itself, before anyone signs in: see
/// `stores/profile.sh`.
const PROFILE: &[u8] = include_bytes!("../stores/profile.json.zst");

/// A profile with no account holds five records and no definition, and its
/// space is under its DID. It is one of the earlier release all the same:
/// making a space, which would write into it, is refused, and every file stays
/// as it was.
#[dialog_common::test]
async fn it_leaves_the_profile_of_an_earlier_release_that_defines_nothing() -> Result<()> {
    let _trial = dialog_reactor::trial::helpers::as_of(dialog_reactor::trial::Build::Trial);
    let tmp = tempfile::tempdir()?;
    let config = SiteConfig {
        profile_name: tonk_cli::site::PROFILE_NAME.to_owned(),
        ..isolated_config(tmp.path())?
    };
    let home = tmp.path().join("_profile");
    unpack(PROFILE, &home)?;
    let kept = files(&home)?;
    let root = tmp.path().join("garden");

    for _ in 0..2 {
        let made = TonkSite::init_at_with(&root, config.clone()).await;
        let refused = format!("{:#}", made.err().context("its profile is held")?);
        assert!(refused.contains("an earlier tonk wrote this"), "{refused}");
        assert!(files(&home)? == kept, "nothing was written into it");
        assert!(!root.exists(), "nor anywhere else");
    }

    let made = tonk_cli::trial::converting(TonkSite::init_at_with(&root, config));
    let site = made.await?;
    assert!(files(&home)? != kept);
    let profile = site.profile.state();
    let peer = site.operator.inner();
    assert!(!profile.needs_migration(peer).await?);
    for domain in ["db.attribute", "db.concept.with", "dialog.concept"] {
        let defined = Selector::new().with_domain(&domain.parse()?);
        let defined = profile.claims().select(defined).to_owned().perform(peer);
        let defined: Vec<_> = defined.await?.try_collect().await?;
        assert!(defined.is_empty(), "{defined:?}");
    }
    Ok(())
}

/// The profile tonk 0.9.5 makes in the home `at`, and the directory it is in.
fn earlier_home(at: &Path) -> Result<PathBuf> {
    let of_dialog = if cfg!(target_os = "macos") {
        "Library/Application Support/dialog"
    } else {
        ".local/share/dialog"
    };
    let home = at.join(of_dialog);
    unpack(PROFILE, &home)?;
    Ok(home)
}

/// What `tonk identity` with `args` says and whether it succeeds, with the
/// switch set or not.
fn identity(home: &Path, args: &[&str], asked: bool) -> Result<(bool, String)> {
    let args = [&["identity"], args].concat();
    let mut run = crate::cli_space::tonk_cmd(home, &args, &[]);
    run.env_remove("XDG_DATA_HOME");
    run.env_remove(dialog_reactor::trial::CONVERT);
    if asked {
        run.env(dialog_reactor::trial::CONVERT, "1");
    }
    let run = run.output()?;
    let said = [run.stdout, run.stderr].concat();
    Ok((run.status.success(), String::from_utf8(said)?))
}

/// The refusal doesn't name the switch, which set before the same command would
/// have this profile replaced.
#[dialog_common::test]
fn it_does_not_reset_the_profile_of_an_earlier_release() -> Result<()> {
    if dialog_reactor::trial::BUILD == dialog_reactor::trial::Build::Release {
        return Ok(());
    }
    let tmp = tempfile::tempdir()?;
    let home = earlier_home(tmp.path())?;
    let kept = files(&home)?;
    let (reset, said) = identity(tmp.path(), &["--reset"], false)?;
    assert!(!reset, "{said}");
    assert!(said.contains("`tonk identity` without `--reset`"), "{said}");
    assert!(!said.contains(dialog_reactor::trial::CONVERT), "{said}");
    assert!(files(&home)? == kept, "nothing was written into it");
    Ok(())
}

/// Whoever resets it all the same can go back: its key is the only thing that
/// makes it this profile, and nothing else holds it.
#[dialog_common::test]
fn it_keeps_the_key_of_a_profile_that_is_reset() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = earlier_home(tmp.path())?;
    let key = tonk_account::peer::kept_key_path(&home, tonk_cli::site::PROFILE_NAME);
    let held = fs::read(&key)?;
    let aside = |n| key.with_file_name(format!("tonk-before-reset-{n}"));

    let (reset, second) = identity(tmp.path(), &["--reset"], true)?;
    assert!(reset, "{second}");
    assert!(second.contains(&format!("kept: {}", aside(1).display())));
    assert_eq!(fs::read(aside(1))?, held);
    let next = fs::read(&key)?;
    assert_ne!(next, held);

    let (reset, third) = identity(tmp.path(), &["--reset"], true)?;
    assert!(reset, "{third}");
    assert_eq!(fs::read(aside(1))?, held, "the first is kept too");
    assert_eq!(fs::read(aside(2))?, next);

    fs::rename(aside(1), &key)?;
    let (opened, first) = identity(tmp.path(), &[], true)?;
    assert!(opened, "{first}");
    assert!(first.contains("did:key:") && !second.contains(first.trim()));
    assert_eq!(fs::read(&key)?, held);
    Ok(())
}

/// Write the files `store` holds, each as hex by its path, under `at`.
fn unpack(store: &[u8], at: &Path) -> Result<()> {
    let mut held = Vec::new();
    std::io::copy(
        &mut ruzstd::decoding::StreamingDecoder::new(store)?,
        &mut held,
    )?;
    let held: BTreeMap<String, String> = serde_json::from_slice(&held)?;
    for (path, bytes) in held {
        let path = at.join(path);
        fs::create_dir_all(path.parent().context("a file is in a directory")?)?;
        fs::write(path, hex::decode(bytes)?)?;
    }
    Ok(())
}

/// Every file under `at`, by its path.
fn files(at: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(at)? {
        let path = entry?.path();
        if path.is_dir() {
            found.extend(files(&path)?);
        } else {
            found.insert(path.clone(), fs::read(path)?);
        }
    }
    Ok(found)
}
