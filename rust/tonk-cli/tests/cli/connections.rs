//! Milestone-one executable coverage of the candidate scoped build preset.
//! This fixture does not implement production invitation import or migration.
use crate::common;

use anyhow::Result;
use dialog_credentials::{Ed25519Signer, Signer};
use dialog_effects::storage::{Directory, Location};
use dialog_repository::SiteAddress;
use dialog_ucan::UcanDelegation;
use dialog_ucan_core::time::{Duration, SystemTime, Timestamp};
use dialog_ucan_core::{DelegationBuilder, DelegationChain};
use dialog_varsig::Principal;
use tonk_cli::site::TonkSite;

async fn scoped_site(
    root: &std::path::Path,
    owner: &Ed25519Signer,
    endpoint: &str,
) -> Result<TonkSite> {
    std::fs::create_dir_all(root)?;
    let root = root.canonicalize()?;
    let config = common::isolated_config(&root)?;
    let unrelated = TonkSite::init_at_with(&root.join("unrelated"), config.clone()).await?;
    let unrelated_subject = unrelated.repository.did();
    let profile = tonk_cli::site::open_profile(
        config.profile_name.clone(),
        config.profile_directory.clone(),
        false,
    )
    .await?;
    let replica = root.join("replica");
    std::fs::create_dir_all(&replica)?;
    let operator = profile
        .session("connection-mount")
        .space(profile.state())
        .base(Directory::At(replica.to_string_lossy().into_owned()))
        .build()
        .await?;
    let expiry = Timestamp::new(SystemTime::now() + Duration::from_secs(90 * 86400))?;
    // The profile already owns an unrelated local space. No target-space signer
    // or wider target-space grant is installed.
    for scope in tonk_invite::connection::candidate_build_scopes(&owner.did()) {
        let grant = DelegationBuilder::new()
            .issuer(Signer::from(owner.clone()))
            .audience(&profile.did())
            .subject(scope.subject.clone())
            .command(scope.command.0.clone())
            .policy(scope.policy())
            .expiration(expiry)
            .try_build()
            .await?;
        profile
            .access()
            .save(UcanDelegation(DelegationChain::new(grant)))
            .perform(&operator)
            .await?;
    }
    tonk_account::peer::mount_verifier(
        profile.storage(),
        Location::new(
            Directory::At(replica.to_string_lossy().into_owned()),
            "main",
        ),
        &owner.did(),
    )
    .await?;
    let site = TonkSite::open_with(&replica, config).await?;
    assert_ne!(site.repository.did(), unrelated_subject);
    // Deliberately wire only content. The legacy remote helper also syncs meta,
    // which is outside these grants and cannot silently be added to the preset.
    let remote = tonk_account::peer::connect(
        SiteAddress::from(dialog_remote_ucan::UcanAddress::new(format!(
            "{endpoint}/ucan/"
        ))),
        site.repository.did(),
        &site.operator,
    )
    .await?;
    let upstream = remote.branch("main").open().perform(&site.operator).await?;
    site.branch()
        .await?
        .handle()
        .set_upstream(&upstream)
        .perform(&site.operator)
        .await?;
    Ok(site)
}

#[dialog_common::test]
async fn connection_candidate_grants_cover_cli_authoring_and_remote_sync() -> Result<()> {
    let s3 =
        dialog_remote_s3::helpers::LocalS3::start_with_auth("test", "test", &["build"]).await?;
    let server = tonk_access_service::helpers::AccessServer::start(
        s3, "build", "test", "test", None, None, None,
    )
    .await?;
    let temp = tempfile::tempdir()?;
    let owner = Ed25519Signer::generate().await?;
    let address = tonk_access_service::helpers::AccessServiceAddress {
        access_service_url: server.endpoint.clone(),
        s3_endpoint: server.s3_server.endpoint.clone(),
        bucket: "build".into(),
        access_key_id: "test".into(),
        secret_access_key: "test".into(),
        service_did: server.service_did.clone(),
        service_seed: server.service_seed.clone(),
    };
    address.provision_subject(owner.did().as_ref()).await?;
    let writer = scoped_site(&temp.path().join("writer"), &owner, &server.endpoint).await?;
    tonk_cli::eval::run_against_site(
        &writer,
        tonk_cli::eval::Source::Inline(format!(
            "{}\n{}\n{}",
            common::ATTRIBUTE_DECL,
            common::CONCEPT_DECL,
            common::VIEW_DECL,
        )),
        tonk_cli::eval::Options::default(),
    )
    .await?;
    tonk_cli::eval::run_against_site(
        &writer,
        tonk_cli::eval::Source::Inline(
            "(assert (task:first-task :task/title \"Scoped build\" :task/done false))\npage!: &agent-page\n  body: '<h1>Scoped build</h1>'\n".into(),
        ),
        tonk_cli::eval::Options::default(),
    ).await?;
    let blob_bytes = b"scoped connection blob roundtrip";
    let blob_file = temp.path().join("asset.txt");
    std::fs::write(&blob_file, blob_bytes)?;
    let blob = tonk_cli::blob::add(&writer, &blob_file, None).await?;
    tonk_cli::sync::push(&writer).await?;
    let expected = writer.branch().await?.handle().revision().unwrap().tree;
    let reader = scoped_site(&temp.path().join("reader"), &owner, &server.endpoint).await?;
    tonk_cli::sync::pull(&reader).await?;
    assert_eq!(
        reader.branch().await?.handle().revision().unwrap().tree,
        expected
    );
    let views = tonk_cli::views::list(&reader).await?;
    assert!(
        views
            .iter()
            .any(|view| view.name.as_deref() == Some("agent-page"))
    );
    let mut readback = Vec::new();
    tonk_cli::blob::cat(&reader, &blob.entity.to_string(), &mut readback).await?;
    assert_eq!(readback, blob_bytes);
    assert!(writer.account_store.account()?.is_none());
    assert!(reader.account_store.account()?.is_none());
    Ok(())
}

async fn agent_link(seed: [u8; 32], remote: &url::Url) -> Result<(String, String)> {
    agent_link_from([82; 32], seed, remote).await
}

async fn agent_link_from(
    owner_seed: [u8; 32],
    seed: [u8; 32],
    remote: &url::Url,
) -> Result<(String, String)> {
    let owner = Signer::from(Ed25519Signer::import(&owner_seed).await?);
    let recipient = Ed25519Signer::import(&seed).await?;
    let scopes = tonk_invite::connection::candidate_build_scopes(&owner.did());
    let expiry = Timestamp::try_from((Timestamp::now().to_unix() + 90 * 86400) as i128)?;
    let mut chains = Vec::new();
    for scope in &scopes {
        let leaf = DelegationBuilder::new()
            .issuer(owner.clone())
            .audience(&recipient.did())
            .subject(scope.subject.clone())
            .command(scope.command.0.clone())
            .policy(scope.policy())
            .expiration(expiry)
            .meta(tonk_invite::home_address_meta(remote))
            .try_build()
            .await?;
        chains.push(DelegationChain::new(leaf));
    }
    let invite =
        tonk_invite::connection::AgentInvite::new(seed, chains, &scopes, remote, Timestamp::now())
            .await?;
    Ok((
        invite.to_url("https://tonk.network/connect")?,
        recipient.did().to_string(),
    ))
}

fn state_bytes(store: &tonk_cli::space::SpaceStore) -> Result<Option<Vec<u8>>> {
    let path = store.root().join("spaces.json");
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Separate processes must not append contact history on read-only queries.
/// A live discovery document is essential: a dead endpoint skips discovery,
/// and repeated opens in one process reuse its discovery cache.
#[tokio::test]
async fn connection_queries_do_not_grow_credentials() -> Result<()> {
    use tonk_cli::{connections, eval, space};

    fn snapshot(
        root: &std::path::Path,
    ) -> Result<std::collections::BTreeMap<std::path::PathBuf, blake3::Hash>> {
        fn visit(
            root: &std::path::Path,
            dir: &std::path::Path,
            files: &mut std::collections::BTreeMap<std::path::PathBuf, blake3::Hash>,
        ) -> Result<()> {
            for entry in std::fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                if entry.file_type()?.is_dir() {
                    visit(root, &path, files)?;
                } else if entry.file_type()?.is_file() {
                    files.insert(
                        path.strip_prefix(root)?.to_owned(),
                        blake3::hash(&std::fs::read(&path)?),
                    );
                }
            }
            Ok(())
        }
        let mut files = std::collections::BTreeMap::new();
        visit(root, root, &mut files)?;
        Ok(files)
    }

    let temp = tempfile::tempdir()?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let remote = url::Url::parse(&format!("http://127.0.0.1:{port}/ucan/"))?;
    let id = format!("did:web:127.0.0.1%3A{port}");
    let document = serde_json::json!({
        "id": id,
        "verificationMethod": [],
        "service": [{
            "id": format!("{id}#access"),
            "type": dialog_remote_ucan::ACCESS_SERVICE,
            "serviceEndpoint": remote.as_str(),
        }],
    });
    let app = axum::Router::new().route(
        "/.well-known/did.json",
        axum::routing::get(move || async move { axum::Json(document) }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let store = space::SpaceStore::at(temp.path().join("state"));
    let (link, _) = agent_link([123; 32], &remote).await?;
    let validated = connections::validate_link(&link, &remote).await?;
    let root = temp.path().join("connection");
    let binding = connections::import_at(&root, &validated, store.clone()).await?;
    let site = connections::open_bound(&root, &binding, store.clone()).await?;
    eval::run_against_site(
        &site,
        eval::Source::Inline(format!(
            "{}\n{}\ntask!: {{title: Polling, done: false}}",
            common::ATTRIBUTE_DECL,
            common::CONCEPT_DECL
        )),
        eval::Options::default(),
    )
    .await?;
    drop(site);
    space::register_connection_bound(&store, "polling", &root, None, binding)?;
    let before = snapshot(&root.join("credentials"))?;
    let binary = std::env::var_os("NEXTEST_BIN_EXE_tonk")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_tonk").into());
    for attempt in 0..3 {
        let mut command = std::process::Command::new(&binary);
        command
            .args(["--space", "polling", "query", "task", "--json"])
            .env("HOME", temp.path())
            .env("TONK_SPACES_STATE", store.root())
            .env("TONK_DAEMON", "0")
            .env("TONK_NO_UPDATE_CHECK", "1")
            .env("DO_NOT_TRACK", "1");
        let output = tokio::task::spawn_blocking(move || command.output()).await??;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("Polling"));
        let after = snapshot(&root.join("credentials"))?;
        let changed: Vec<_> = after
            .iter()
            .filter(|(path, hash)| before.get(*path) != Some(*hash))
            .map(|(path, _)| path)
            .collect();
        assert!(
            after == before,
            "query {attempt} changed credential files: {changed:?}"
        );
    }
    server.abort();
    Ok(())
}

#[dialog_common::test]
async fn connection_import_and_resume_ignore_all_ambient_account_states() -> Result<()> {
    use tonk_cli::connections;

    let temp = tempfile::tempdir()?;
    let remote = url::Url::parse("http://127.0.0.1:9/ucan/")?;
    let owner = Ed25519Signer::import(&[82; 32]).await?;
    let cases = [
        ("absent", None),
        ("same", Some(owner.did().to_string())),
        ("unrelated", Some("did:key:unrelated-account".into())),
    ];
    for (index, (name, account)) in cases.into_iter().enumerate() {
        let store = tonk_cli::space::SpaceStore::at(temp.path().join(format!("state-{name}")));
        if let Some(account) = account {
            store.set_account(Some(tonk_cli::space::AccountRecord::new(account)))?;
        }
        let before = state_bytes(&store)?;
        let (link, recipient) = agent_link([100 + index as u8; 32], &remote).await?;
        let validated = connections::validate_link(&link, &remote).await?;
        let root = temp.path().join(format!("connection-{name}"));
        let binding = connections::import_at(&root, &validated, store.clone()).await?;
        assert_eq!(binding.recipient, recipient);
        assert_eq!(
            state_bytes(&store)?,
            before,
            "{name} import changed account state"
        );
        let reopened = connections::open_bound(&root, &binding, store.clone()).await?;
        assert_eq!(reopened.profile.did().to_string(), recipient);
        drop(reopened);
        assert_eq!(
            state_bytes(&store)?,
            before,
            "{name} resume changed account state"
        );
    }

    let malformed = tonk_cli::space::SpaceStore::at(temp.path().join("state-malformed"));
    std::fs::create_dir_all(malformed.root())?;
    std::fs::write(malformed.root().join("spaces.json"), b"legacy-not-json")?;
    let before = state_bytes(&malformed)?;
    let (link, recipient) = agent_link([110; 32], &remote).await?;
    let validated = connections::validate_link(&link, &remote).await?;
    let root = temp.path().join("connection-malformed");
    let binding = connections::import_at(&root, &validated, malformed.clone()).await?;
    assert_eq!(binding.recipient, recipient);
    let reopened = connections::open_bound(&root, &binding, malformed.clone()).await?;
    assert_eq!(reopened.profile.did().to_string(), recipient);
    drop(reopened);
    assert_eq!(state_bytes(&malformed)?, before);
    assert!(
        malformed.load().is_err(),
        "malformed ambient state was repaired"
    );
    Ok(())
}

#[dialog_common::test]
async fn connections_from_different_issuers_and_spaces_remain_isolated() -> Result<()> {
    use tonk_cli::connections;

    let temp = tempfile::tempdir()?;
    let store = tonk_cli::space::SpaceStore::at(temp.path().join("state"));
    let first_remote = url::Url::parse("http://127.0.0.1:9/ucan/")?;
    let second_remote = url::Url::parse("http://127.0.0.1:8/ucan/")?;
    let fixtures = [
        agent_link_from([41; 32], [51; 32], &first_remote).await?,
        agent_link_from([42; 32], [52; 32], &second_remote).await?,
        agent_link_from([41; 32], [53; 32], &first_remote).await?,
    ];
    let remotes = [&first_remote, &second_remote, &first_remote];
    let mut bindings = Vec::new();
    for (index, ((link, recipient), remote)) in fixtures.into_iter().zip(remotes).enumerate() {
        let validated = connections::validate_link(&link, remote).await?;
        let root = temp.path().join(format!("connection-{index}"));
        let binding = connections::import_at(&root, &validated, store.clone()).await?;
        assert_eq!(binding.recipient, recipient);
        let reopened = connections::open_bound(&root, &binding, store.clone()).await?;
        assert_eq!(reopened.profile.did().to_string(), recipient);
        drop(reopened);
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join(connections::MARKER_FILE))?)?;
        assert_eq!(manifest["remote"], remote.to_string());
        bindings.push(binding);
    }
    assert_ne!(bindings[0].subject, bindings[1].subject);
    assert_eq!(bindings[0].subject, bindings[2].subject);
    assert_eq!(
        bindings
            .iter()
            .map(|binding| &binding.id)
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        3
    );
    assert_eq!(
        bindings
            .iter()
            .map(|binding| &binding.recipient)
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        3
    );
    assert!(!store.root().exists());
    Ok(())
}

#[dialog_common::test]
async fn connection_import_preserves_identity_private_credentials_and_offline_edits() -> Result<()>
{
    use std::os::unix::fs::PermissionsExt as _;
    use tonk_cli::connections;
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("scoped");
    let ambient = tonk_cli::space::SpaceStore::at(temp.path().join("ambient"));
    let remote = url::Url::parse("http://127.0.0.1:9/ucan/")?;
    let (link, recipient) = agent_link([84; 32], &remote).await?;
    let validated = connections::validate_link(&link, &remote).await?;
    let binding = connections::import_at(&root, &validated, ambient.clone()).await?;
    assert_eq!(binding.recipient, recipient);
    assert!(!root.join("main").exists());
    assert!(root.join("data/main").is_dir());
    let key = root.join("credentials/dialog.credential/credential/key/invitation");
    assert_eq!(std::fs::metadata(&key)?.permissions().mode() & 0o777, 0o600);
    assert_eq!(
        std::fs::metadata(root.join("credentials"))?
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let journal = std::fs::read_to_string(root.join(connections::MARKER_FILE))?;
    assert!(!journal.contains(&link));
    assert!(!journal.contains(&hex::encode([84; 32])));
    let site = connections::open_bound(&root, &binding, ambient.clone()).await?;
    assert!(site.is_scoped());
    assert_eq!(site.profile.did().to_string(), recipient);
    assert!(!site.profile.holds_key(&site.repository.did()).await?);
    assert!(
        tonk_cli::site::Identity::of(&site)
            .await?
            .account()
            .is_none()
    );
    tonk_cli::eval::run_against_site(
        &site,
        tonk_cli::eval::Source::Inline(format!(
            "{}\n{}",
            common::ATTRIBUTE_DECL,
            common::CONCEPT_DECL
        )),
        tonk_cli::eval::Options::default(),
    )
    .await?;
    let tree = site.branch().await?.handle().revision().unwrap().tree;
    drop(site);
    // Repeated import must not rewrite the replica or replace the retained key.
    assert_eq!(
        connections::import_at(&root, &validated, ambient.clone()).await?,
        binding
    );
    let reopened = connections::open_bound(&root, &binding, ambient.clone()).await?;
    assert_eq!(
        reopened.branch().await?.handle().revision().unwrap().tree,
        tree
    );
    assert_eq!(reopened.profile.did().to_string(), recipient);
    assert!(
        !ambient.root().exists(),
        "scoped work must not initialize ambient account state"
    );
    let report = tonk_cli::sync::rejection_report(&reopened, "agent", "expired").await;
    assert!(!report.contains("account login"));
    assert!(report.contains("local edits are retained"));
    Ok(())
}

#[dialog_common::test]
async fn connection_rejects_legacy_opens_binding_loss_and_missing_credentials() -> Result<()> {
    use tonk_cli::connections;
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("scoped");
    let config = common::isolated_config(temp.path())?;
    let remote = url::Url::parse("http://127.0.0.1:9/ucan/")?;
    let (link, _) = agent_link([85; 32], &remote).await?;
    let validated = connections::validate_link(&link, &remote).await?;
    let binding = connections::import_at(&root, &validated, config.account_store.clone()).await?;
    for directory in [&root, &root.join("data")] {
        assert!(
            TonkSite::open_with(directory, config.clone())
                .await
                .is_err()
        );
        assert!(
            TonkSite::init_at_with(directory, config.clone())
                .await
                .is_err()
        );
        assert!(
            tonk_cli::site::transplant_at_with(directory, "wrong", config.clone())
                .await
                .is_err()
        );
    }
    assert!(!root.join("main").exists());
    let marker = std::fs::read(root.join(connections::MARKER_FILE))?;
    std::fs::remove_file(root.join(connections::MARKER_FILE))?;
    assert!(connections::binding_at(&root).is_err());
    assert!(TonkSite::init_at_with(&root, config.clone()).await.is_err());
    std::fs::write(root.join(connections::MARKER_FILE), marker)?;
    let mut altered = binding.clone();
    altered.subject = altered.recipient.clone();
    assert!(
        connections::open_bound(&root, &altered, config.account_store.clone())
            .await
            .is_err()
    );
    let sentinel = root.join("data").join(connections::DATA_MARKER_FILE);
    std::fs::write(&sentinel, "wrong-binding")?;
    assert!(
        connections::import_at(&root, &validated, config.account_store.clone())
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&sentinel)?, "wrong-binding");
    std::fs::write(&sentinel, &binding.id)?;
    std::fs::create_dir(root.join("main"))?;
    assert!(
        connections::import_at(&root, &validated, config.account_store.clone())
            .await
            .is_err()
    );
    assert!(
        connections::open_bound(&root, &binding, config.account_store.clone())
            .await
            .is_err()
    );
    std::fs::remove_dir(root.join("main"))?;
    let key = root.join("credentials/dialog.credential/credential/key/invitation");
    std::fs::remove_file(&key)?;
    assert!(
        connections::open_bound(&root, &binding, config.account_store.clone())
            .await
            .is_err()
    );
    assert!(
        connections::import_at(&root, &validated, config.account_store)
            .await
            .is_err()
    );
    assert!(
        !key.exists(),
        "missing ready credentials must never be regenerated"
    );
    Ok(())
}

#[dialog_common::test]
async fn connection_resumes_saved_credentials_without_bearer_and_preserves_distinct_invites()
-> Result<()> {
    use tonk_cli::connections;
    let temp = tempfile::tempdir()?;
    let store = tonk_cli::space::SpaceStore::at(temp.path().join("state"));
    let remote = url::Url::parse("http://127.0.0.1:9/ucan/")?;
    let (link, _) = agent_link([86; 32], &remote).await?;
    let validated = connections::validate_link(&link, &remote).await?;
    let root = temp.path().join("scoped");
    let binding = connections::import_at(&root, &validated, store.clone()).await?;
    let file = root.join(connections::MARKER_FILE);
    let original: serde_json::Value = serde_json::from_slice(&std::fs::read(&file)?)?;
    for phase in ["preparing", "credentials", "mounted"] {
        let mut checkpoint = original.clone();
        checkpoint["phase"] = phase.into();
        std::fs::write(&file, serde_json::to_vec(&checkpoint)?)?;
        let reopened = connections::open_bound(&root, &binding, store.clone()).await?;
        assert_eq!(reopened.profile.did().to_string(), binding.recipient);
        drop(reopened);
        let completed: serde_json::Value = serde_json::from_slice(&std::fs::read(&file)?)?;
        assert_eq!(completed["phase"], "ready");
    }
    let (other_link, _) = agent_link([87; 32], &remote).await?;
    let other = connections::validate_link(&other_link, &remote).await?;
    assert_ne!(binding.id, other.binding().id);
    assert_eq!(binding.subject, other.binding().subject);
    assert!(
        connections::import_at(&root, &other, store.clone())
            .await
            .is_err()
    );
    let other_root = temp.path().join("other");
    let other_binding = connections::import_at(&other_root, &other, store.clone()).await?;
    assert_ne!(
        connections::open_bound(&other_root, &other_binding, store)
            .await?
            .profile
            .did()
            .to_string(),
        binding.recipient
    );
    Ok(())
}

#[dialog_common::test]
async fn connection_refuses_foreign_directories_and_symlinked_storage_before_writing() -> Result<()>
{
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use tonk_cli::connections;
    let temp = tempfile::tempdir()?;
    let store = tonk_cli::space::SpaceStore::at(temp.path().join("state"));
    let remote = url::Url::parse("http://127.0.0.1:9/ucan/")?;
    let (link, _) = agent_link([88; 32], &remote).await?;
    let validated = connections::validate_link(&link, &remote).await?;
    let foreign = temp.path().join("foreign");
    std::fs::create_dir(&foreign)?;
    std::fs::set_permissions(&foreign, std::fs::Permissions::from_mode(0o755))?;
    std::fs::write(foreign.join("keep"), b"unrelated edits")?;
    assert!(
        connections::import_at(&foreign, &validated, store.clone())
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::metadata(&foreign)?.permissions().mode() & 0o777,
        0o755
    );
    assert!(
        connections::open_bound(&foreign, validated.binding(), store.clone())
            .await
            .is_err()
    );
    assert!(!foreign.join(".connection.lock").exists());
    let root = temp.path().join("scoped");
    let binding = connections::import_at(&root, &validated, store.clone()).await?;
    let credentials = root.join("credentials");
    let saved = root.join("saved-credentials");
    std::fs::rename(&credentials, &saved)?;
    symlink(&foreign, &credentials)?;
    assert!(
        connections::import_at(&root, &validated, store.clone())
            .await
            .is_err()
    );
    assert!(
        connections::open_bound(&root, &binding, store)
            .await
            .is_err()
    );
    assert!(!foreign.join("invitation").exists());
    assert_eq!(std::fs::read(foreign.join("keep"))?, b"unrelated edits");
    Ok(())
}

#[dialog_common::test]
async fn connection_rejects_local_upstream_without_silently_repairing_it() -> Result<()> {
    use tonk_cli::connections;
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("scoped");
    let store = tonk_cli::space::SpaceStore::at(temp.path().join("state"));
    let remote = url::Url::parse("http://127.0.0.1:9/ucan/")?;
    let (link, _) = agent_link([89; 32], &remote).await?;
    let validated = connections::validate_link(&link, &remote).await?;
    let binding = connections::import_at(&root, &validated, store.clone()).await?;
    let site = connections::open_bound(&root, &binding, store.clone()).await?;
    let local = site
        .repository
        .branch("local-only")
        .open()
        .perform(&site.operator)
        .await?;
    site.branch()
        .await?
        .handle()
        .set_upstream(&local)
        .perform(&site.operator)
        .await?;
    drop(site);
    assert!(
        connections::open_bound(&root, &binding, store.clone())
            .await
            .is_err()
    );
    assert!(
        connections::import_at(&root, &validated, store)
            .await
            .is_err()
    );
    Ok(())
}

#[test]
fn named_installation_metadata_is_bounded_stable_and_local() -> Result<()> {
    use tonk_cli::connections::{installation_receipt, validate_agent_name};
    let first = tempfile::tempdir()?;
    let second = tempfile::tempdir()?;
    let grant = "a".repeat(64);
    for invalid in [
        "",
        " ",
        " leading",
        "trailing ",
        "line\nbreak",
        "control\0",
        "direction\u{202e}",
        &"é".repeat(51),
    ] {
        assert!(validate_agent_name(invalid).is_err(), "{invalid:?}");
        assert!(installation_receipt(first.path(), &grant, Some(invalid)).is_err());
    }
    assert_eq!(std::fs::read_dir(first.path())?.count(), 0);
    let named = installation_receipt(first.path(), &grant, Some("Codex · 日本語 <b>"))?;
    assert_eq!(named.name, "Codex · 日本語 <b>");
    assert_eq!(installation_receipt(first.path(), &grant, None)?, named);
    assert!(installation_receipt(first.path(), &grant, Some("Changed")).is_err());
    assert_ne!(
        installation_receipt(first.path(), &"b".repeat(64), None)?.installation,
        named.installation
    );
    let copied = installation_receipt(second.path(), &grant, Some("Codex · 日本語 <b>"))?;
    assert_ne!(named.installation, copied.installation);
    assert_eq!(named.grant, copied.grant);
    let saved = std::fs::read_to_string(
        first
            .path()
            .join(format!("agent-installation-{grant}.json")),
    )?;
    assert!(!saved.contains("credentials") && !saved.contains(first.path().to_str().unwrap()));
    Ok(())
}

/// A setup recreated from scratch on every run (CI) names its own
/// installation, so separate imports confirm the same one; once saved, a
/// different identity is refused like a changed agent name.
#[test]
fn a_chosen_installation_is_shared_across_imports_and_kept_on_retry() -> Result<()> {
    use tonk_cli::connections::installation_receipt_as;
    let first = tempfile::tempdir()?;
    let second = tempfile::tempdir()?;
    let grant = "a".repeat(64);
    let chosen = "0123456789abcdef0123456789abcdef";

    for invalid in [
        "",
        "0123",
        &"G".repeat(32),
        &"A".repeat(32),
        &"a".repeat(33),
    ] {
        assert!(installation_receipt_as(first.path(), &grant, None, Some(invalid)).is_err());
    }
    assert_eq!(std::fs::read_dir(first.path())?.count(), 0);

    let one = installation_receipt_as(first.path(), &grant, Some("CI"), Some(chosen))?;
    let other = installation_receipt_as(second.path(), &grant, Some("CI"), Some(chosen))?;
    assert_eq!(
        one, other,
        "two from-scratch imports confirm one installation"
    );
    assert_eq!(one.installation, chosen);
    assert_eq!(
        installation_receipt_as(first.path(), &grant, None, None)?,
        one,
        "a retry without the option keeps the saved identity"
    );
    let changed = "fedcba9876543210fedcba9876543210";
    assert!(installation_receipt_as(first.path(), &grant, None, Some(changed)).is_err());
    Ok(())
}
