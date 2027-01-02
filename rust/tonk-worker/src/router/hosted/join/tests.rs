use dialog_credentials::{Ed25519Signer, Signer};
use dialog_ucan_core::DelegationBuilder;
use dialog_ucan_core::subject::Subject as UcanSubject;
use dialog_varsig::Principal as _;

use super::*;

fn remote() -> url::Url {
    url::Url::parse("https://tonk.example/ucan/").unwrap()
}

/// An open invite to `space`, as a share link carries one: `space ->
/// link key` for `command` (`[]` is every command), the key's seed beside
/// it, expiring at `expires` when given.
pub(crate) async fn invite(
    space: &Ed25519Signer,
    command: &[&str],
    expires: Option<Timestamp>,
) -> Invite {
    invite_at(space, command, expires, &remote()).await
}

async fn invite_at(
    space: &Ed25519Signer,
    command: &[&str],
    expires: Option<Timestamp>,
    remote: &url::Url,
) -> Invite {
    let seed: [u8; 32] = rand::random();
    let key = Ed25519Signer::import(&seed).await.unwrap();
    let mut root = DelegationBuilder::new()
        .issuer(Signer::from(space.clone()))
        .audience(&key.did())
        .subject(UcanSubject::Specific(space.did()))
        .command(
            command
                .iter()
                .map(|segment| (*segment).to_owned())
                .collect(),
        )
        .meta(tonk_invite::home_address_meta(remote));
    if let Some(expires) = expires {
        root = root.expiration(expires);
    }
    let chain = DelegationChain::new(root.try_build().await.unwrap());
    Invite::new(chain, InviteAudience::Open { seed }, Some(remote.clone()))
        .await
        .unwrap()
}

fn verbs(chains: &[DelegationChain]) -> Vec<String> {
    let mut verbs: Vec<String> = chains
        .iter()
        .map(|chain| chain.proofs().last().unwrap().command().0[1].clone())
        .collect();
    verbs.sort();
    verbs.dedup();
    verbs
}

#[dialog_common::test]
async fn a_read_join_grants_only_reads() {
    let space = Ed25519Signer::generate().await.unwrap();
    let agent = Ed25519Signer::generate().await.unwrap().did();
    let offer = Offer::of(invite(&space, &[], None).await).unwrap();
    assert!(offer.write, "a member's link allows writing");
    assert_eq!(offer.subject, space.did());
    let chains = offer
        .grant(&agent, Level::Read, Timestamp::now())
        .await
        .unwrap();
    assert!(!chains.is_empty());
    assert_eq!(verbs(&chains), ["get"]);
    for chain in &chains {
        assert_eq!(chain.audience(), &agent);
        assert_eq!(chain.subject(), Some(&space.did()));
    }
}

#[dialog_common::test]
async fn a_write_join_grants_reads_and_writes() {
    let space = Ed25519Signer::generate().await.unwrap();
    let agent = Ed25519Signer::generate().await.unwrap().did();
    let offer = Offer::of(invite(&space, &[], None).await).unwrap();
    let chains = offer
        .grant(&agent, Level::ReadWrite, Timestamp::now())
        .await
        .unwrap();
    assert_eq!(verbs(&chains), ["get", "put"]);
}

#[dialog_common::test]
async fn a_read_only_link_offers_no_writing() {
    let space = Ed25519Signer::generate().await.unwrap();
    let agent = Ed25519Signer::generate().await.unwrap().did();
    let offer = Offer::of(invite(&space, &["use", "get"], None).await).unwrap();
    assert!(!offer.write);
    let refused = offer
        .grant(&agent, Level::ReadWrite, Timestamp::now())
        .await
        .unwrap_err();
    assert!(refused.contains("not change it"), "{refused}");
    let chains = offer
        .grant(&agent, Level::Read, Timestamp::now())
        .await
        .unwrap();
    assert_eq!(verbs(&chains), ["get"]);
}

#[dialog_common::test]
async fn a_grant_ends_no_later_than_its_link() {
    let space = Ed25519Signer::generate().await.unwrap();
    let agent = Ed25519Signer::generate().await.unwrap().did();
    let now = Timestamp::now();
    let soon = Timestamp::try_from(i128::from(now.to_unix() + 3_600)).unwrap();
    let offer = Offer::of(invite(&space, &[], Some(soon)).await).unwrap();
    let chains = offer.grant(&agent, Level::Read, now).await.unwrap();
    for chain in &chains {
        assert_eq!(
            chain.expiration().map(|at| at.to_unix()),
            Some(soon.to_unix())
        );
    }

    let unbounded = Offer::of(invite(&space, &[], None).await).unwrap();
    let chains = unbounded.grant(&agent, Level::Read, now).await.unwrap();
    assert_eq!(
        chains[0].expiration().map(|at| at.to_unix()),
        Some(now.to_unix() + DEFAULT_GRANT_TTL_SECONDS)
    );
}

#[dialog_common::test]
async fn an_expired_link_offers_nothing() {
    let space = Ed25519Signer::generate().await.unwrap();
    let past = Timestamp::try_from(i128::from(Timestamp::now().to_unix() - 60)).unwrap();
    let refused = Offer::of(invite(&space, &[], Some(past)).await).unwrap_err();
    assert!(refused.contains("expired"), "{refused}");
}

#[dialog_common::test]
async fn an_invite_addressed_to_someone_is_refused() {
    let space = Ed25519Signer::generate().await.unwrap();
    let person = Ed25519Signer::generate().await.unwrap();
    let chain = DelegationChain::new(
        DelegationBuilder::new()
            .issuer(Signer::from(space.clone()))
            .audience(&person.did())
            .subject(UcanSubject::Specific(space.did()))
            .command(vec![])
            .try_build()
            .await
            .unwrap(),
    );
    let scoped = Invite::new(chain, InviteAudience::Scoped, Some(remote()))
        .await
        .unwrap();
    let refused = Offer::of(scoped).unwrap_err();
    assert!(refused.contains("addressed to one person"), "{refused}");
}

#[dialog_common::test]
async fn a_grant_body_opens_only_for_its_agent_and_space() {
    let space = Ed25519Signer::generate().await.unwrap();
    let agent = Ed25519Signer::generate().await.unwrap().did();
    let other = Ed25519Signer::generate().await.unwrap().did();
    let offer = Offer::of(invite(&space, &[], None).await).unwrap();
    let chains = offer
        .grant(&agent, Level::Read, Timestamp::now())
        .await
        .unwrap();
    let body = GrantBody::new(&offer, &chains).unwrap();
    let body: GrantBody = serde_json::from_str(&serde_json::to_string(&body).unwrap()).unwrap();

    let (opened, entry) = body.open(&agent).unwrap();
    assert_eq!(opened.len(), chains.len());
    assert_eq!(entry.space, space.did());
    assert_eq!(entry.address.as_deref(), Some(remote().as_str()));

    assert!(body.open(&other).is_err(), "addressed to another agent");
    let mut elsewhere = body;
    elsewhere.space = other.to_string();
    assert!(elsewhere.open(&agent).is_err(), "grants another space");
}

#[dialog_common::test]
async fn a_link_that_is_not_one_is_refused_before_any_fetch() {
    for link in [
        "",
        "not a link",
        "ftp://tonk.example/space/x",
        "http://tonk.example/space/x",
    ] {
        let refused = read_link(link, None).await.unwrap_err();
        assert!(!refused.contains(link) || link.is_empty(), "{refused}");
    }
}

/// A `/@/` shortcut on a host that is not Tonk's is refused before it is
/// fetched, so a pasted link cannot make this service request any URL.
/// `example.invalid` cannot resolve: if it were fetched, the refusal would
/// be the fetch failure's, not this one.
#[dialog_common::test]
async fn a_shortcut_on_another_host_is_refused_before_any_fetch() {
    for (link, origin) in [
        ("https://example.invalid/@/abc#seed", None),
        (
            "https://example.invalid/@/abc#seed",
            Some("https://tonk.network"),
        ),
        ("https://tonk.network.example.invalid/@/abc#seed", None),
        ("https://tonk.network:8443/@/abc#seed", None),
        ("http://localhost:9/@/abc#seed", None),
        (
            "http://localhost:9/@/abc#seed",
            Some("http://localhost:8787"),
        ),
    ] {
        let refused = read_link(link, origin).await.unwrap_err();
        assert_eq!(refused, "That is not a Tonk invite link.", "{link}");
    }
}

#[dialog_common::test]
fn shortcuts_expand_only_on_tonk_origins_and_the_served_one() {
    let url = |link: &str| url::Url::parse(link).unwrap();
    assert!(shortcut_origin(&url("https://tonk.network/@/a#s"), None));
    assert!(shortcut_origin(&url("https://tonk.foundation/@/a#s"), None));
    assert!(shortcut_origin(
        &url("http://localhost:8787/@/a#s"),
        Some("http://localhost:8787/")
    ));
    assert!(shortcut_origin(
        &url("https://staging.tonk.example/@/a#s"),
        Some("https://staging.tonk.example")
    ));
    assert!(!shortcut_origin(&url("http://tonk.network/@/a#s"), None));
    assert!(!shortcut_origin(&url("https://evil.example/@/a#s"), None));
    assert!(!shortcut_origin(
        &url("https://evil.example/@/a#s"),
        Some("https://tonk.network")
    ));
}

#[dialog_common::test]
fn direct_join_records_access_and_the_receipt_offers_leave() {
    let tools = tools();
    let join = tools.iter().find(|tool| tool["name"] == JOIN).unwrap();
    assert_eq!(join["_meta"]["ui"]["resourceUri"], CARD_URI);
    assert_eq!(join["annotations"]["readOnlyHint"], false);
    let accept = tools.iter().find(|tool| tool["name"] == ACCEPT).unwrap();
    assert_eq!(accept["_meta"]["ui"]["visibility"], json!(["app"]));
    assert_eq!(accept["_meta"]["openai/visibility"], "private");
    assert_eq!(accept["annotations"]["readOnlyHint"], false);
    assert_eq!(accept["annotations"]["destructiveHint"], false);
    let card = read_resource(CARD_URI, "https://tonk.example").unwrap();
    let text = card["contents"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("tonk_leave_space"),
        "the receipt offers Leave"
    );
    assert!(read_resource("ui://tonk/other", "https://tonk.example").is_none());
}

#[dialog_common::test]
fn it_wears_the_in_agent_stylesheet_and_loads_only_fonts() {
    let card = read_resource(CARD_URI, "https://tonk.example/").unwrap();
    let content = &card["contents"][0];
    let text = content["text"].as_str().unwrap();
    assert!(!text.contains(super::super::in_agent::MARK));
    assert!(
        text.contains("--tonk-text:"),
        "the shared tokens are inlined"
    );
    assert!(text.contains("https://tonk.example/in-agent/fonts/"));
    assert_eq!(content["_meta"]["ui"]["csp"]["connectDomains"], json!([]));
    assert_eq!(
        content["_meta"]["ui"]["csp"]["resourceDomains"],
        json!(["https://tonk.example"])
    );
    assert_eq!(
        content["_meta"]["openai/widgetCSP"]["resource_domains"],
        json!(["https://tonk.example"])
    );
}

#[dialog_common::test]
fn it_names_each_disc_and_draws_no_spinner() {
    let text = CARD;
    for state in ["saving", "broken"] {
        assert!(
            !text.contains(&format!("data-state=\"{state}\"")),
            "a disc is drawn {state}"
        );
    }
    assert!(!text.contains("@keyframes"), "the card animates a spinner");
    for disc in text.split("class=\"tonk-disc\"").skip(1) {
        let tag = disc.split_once('>').unwrap().0;
        assert!(
            tag.contains("role=\"img\""),
            "a disc is not an image: {tag}"
        );
        assert!(tag.contains("aria-label="), "a disc is not named: {tag}");
    }
}

#[cfg(all(feature = "integration-tests", not(target_arch = "wasm32")))]
#[dialog_common::test]
async fn a_guest_redeems_a_passlink_without_an_account() {
    use dialog_common::helpers::Provisionable as _;
    use dialog_effects::storage::Directory;
    use tonk_access_service::helpers::AccessServiceAddress;

    let service = AccessServiceAddress::start(Default::default())
        .await
        .unwrap();
    let remote = url::Url::parse(&service.address.ucan_endpoint()).unwrap();
    let space = Ed25519Signer::generate().await.unwrap();
    service
        .address
        .provision_subject(space.did().as_ref())
        .await
        .unwrap();
    let base = format!("/api/repository/{}/branch/main", space.did());
    let directory = || {
        Directory::At(
            std::env::temp_dir()
                .join(format!("guest-test-{}", rand::random::<u64>()))
                .to_string_lossy()
                .into_owned(),
        )
    };
    let post = |path: &str, document: &str| {
        Request::post(format!("{base}/{path}"))
            .header(header::CONTENT_TYPE, "text/plain")
            .body(Body::from(document.to_owned()))
            .unwrap()
    };

    for (command, writable) in [(&[][..], true), (&["use", "get"][..], false)] {
        let invite = invite_at(&space, command, None, &remote).await;
        let link = invite
            .to_url(&remote.origin().ascii_serialization())
            .unwrap();
        let offer = read_link(&link, None).await.unwrap();
        assert!(
            GuestGrant::redeem(
                &offer,
                &url::Url::parse("https://other.example/ucan/").unwrap()
            )
            .await
            .is_err()
        );
        let (guest, receipt) = GuestGrant::from_link(&link, &remote).await.unwrap();
        assert_eq!(receipt["guest"], true);
        assert_eq!(receipt["access"], if writable { "write" } else { "read" });
        let stored = serde_json::to_vec(&guest).unwrap();
        let guest: GuestGrant = serde_json::from_slice(&stored).unwrap();
        let note = "guest-note!:\n  this: urn:guest:shared\n  title: \"shared note\"\n";
        if writable {
            guest.run(true, "attribute!: &guest-title\n  description: Title\n  the: \"guest.test/title\"\n  as: text\nconcept!: &guest-note\n  description: Note\n  with:\n    title: guest-title\n").await.unwrap();
            guest.run(true, note).await.unwrap();
        } else {
            assert!(guest.run(true, note).await.is_err());
        }
        let found = guest
            .run(false, "guest-note:\n  title: ?title\n")
            .await
            .unwrap();
        assert!(found["matches_after"].to_string().contains("shared note"));
        let other = GuestGrant::redeem(&offer, &remote).await.unwrap();
        assert_ne!(guest.chains[0].audience(), other.chains[0].audience());
        let peer = guest.open(directory()).await.unwrap();
        let pull = peer.call(post("sync/pull", "")).await;
        assert!(pull.status().is_success(), "guest pull: {}", pull.status());
        let doc = format!(
            "attribute!: &guest-{}\n  description: Guest test\n  the: \"guest.test/{}\"\n  as: text",
            if writable { "one" } else { "two" },
            if writable { "one" } else { "two" }
        );
        let edit = peer.call(post("evaluate?transact=true", &doc)).await;
        assert!(
            edit.status().is_success(),
            "guest local edit: {}",
            edit.status()
        );
        let push = peer.call(post("sync/push", "")).await;
        assert_eq!(
            push.status().is_success(),
            writable,
            "guest push: {}",
            push.status()
        );
        peer.close().await;
    }
    service.stop().await.unwrap();
}
