use super::*;
use tonk_invite::personal::{Action, Device, Impact, Link, Request, Scope, Slot};

struct Actor {
    root: Did,
    signer: Signer,
    identity: DelegationChain,
    path: Option<DelegationChain>,
}

impl Actor {
    async fn new(root: &Ed25519Signer, path: Option<&DelegationChain>) -> Self {
        let device = Ed25519Signer::generate().await.unwrap();
        let identity =
            tonk_identity::delegation::mint_device_delegation(root.clone(), &device.did())
                .await
                .unwrap();
        let path = path.map(|p| p.push(identity.proofs().next().unwrap().clone()).unwrap());
        Self {
            root: root.did(),
            signer: device.into(),
            identity,
            path,
        }
    }
    async fn send(
        &self,
        f: &Fixture,
        slot: &Slot,
        action: Action,
    ) -> Result<Value, InvitationError> {
        let client = Device {
            account: &self.root,
            signer: &self.signer,
            identity: Some(&self.identity),
        };
        let body = client
            .request(slot.clone(), action, self.path.as_ref())
            .await
            .unwrap();
        assert!(is_invitation(&body));
        let mut endpoint = f.service();
        endpoint.now = Timestamp::now().to_unix();
        endpoint.handle(&body).await
    }
    /// Sign a management request by hand, naming the audience of the
    /// request and of the proof of write access inside it.
    async fn manage_to(
        &self,
        f: &Fixture,
        slot: &Slot,
        action: Action,
        audience: &Did,
        authority_audience: &Did,
    ) -> Result<Value, InvitationError> {
        let path = self.path.as_ref().unwrap();
        let authority = InvocationBuilder::new()
            .issuer(self.signer.clone())
            .audience(authority_audience)
            .subject(&slot.space)
            .command(vec!["use".into(), "personal-invite".into()])
            .expiration(f.expiration())
            .proofs(path.proof_cids().to_vec())
            .try_build()
            .await
            .unwrap();
        let authority = InvocationChain::new(authority, path.export().collect())
            .to_bytes()
            .unwrap();
        let request = serde_json::to_string(&Request {
            slot: slot.clone(),
            action,
            authority: Some(bs58::encode(authority).into_string()),
        })
        .unwrap();
        let call = InvocationBuilder::new()
            .issuer(self.signer.clone())
            .audience(audience)
            .subject(&self.root)
            .command(vec!["personal-invite".into()])
            .expiration(f.expiration())
            .arguments([("request".to_owned(), Promised::String(request))].into())
            .proofs(self.identity.proof_cids().to_vec())
            .try_build()
            .await
            .unwrap();
        let body = InvocationChain::new(call, self.identity.export().collect())
            .to_bytes()
            .unwrap();
        f.service().handle(&body).await
    }
    async fn manage(&self, f: &Fixture, slot: &Slot, action: Action) -> Impact {
        serde_json::from_value(self.send(f, slot, action).await.unwrap()).unwrap()
    }
    async fn prepare(&self, f: &Fixture, slot: &Slot, account: &Did) -> Impact {
        let revision = self.manage(f, slot, Action::Inspect).await.revision;
        self.manage(
            f,
            slot,
            Action::Prepare {
                revision,
                account: account.clone(),
            },
        )
        .await
    }
    async fn settle(&self, state: &Impact, slot: &Slot, recipient: &Did) -> Action {
        state
            .settlement(
                slot,
                &self.signer,
                self.path.as_ref().unwrap(),
                recipient,
                &"https://tonk.example/ucan/".parse().unwrap(),
            )
            .await
            .unwrap()
    }
}

async fn grant(f: &Fixture, to: &Ed25519Signer, command: Vec<String>) -> DelegationChain {
    DelegationChain::new(
        DelegationBuilder::new()
            .issuer(Signer::from(f.space.clone()))
            .audience(&to.did())
            .subject(Subject::Specific(f.space.did()))
            .command(command)
            .try_build()
            .await
            .unwrap(),
    )
}
fn get() -> Action {
    Action::Get {
        scope: Scope::Write,
        expires: None,
    }
}
fn claim(token: &str) -> Action {
    Action::Claim {
        token: token.into(),
    }
}

#[dialog_common::test]
async fn personal_requests_are_addressed_to_their_subjects() {
    let f = Fixture::new().await;
    let slot = Slot {
        space: f.space.did(),
        inviter: f.sender.did(),
    };
    let path = grant(&f, &f.sender, vec!["use".into()]).await;
    let owner = Actor::new(&f.sender, Some(&path)).await;
    let body = Device {
        account: &owner.root,
        signer: &owner.signer,
        identity: Some(&owner.identity),
    }
    .request(slot, get(), owner.path.as_ref())
    .await
    .unwrap();
    let call = InvocationChain::<AnySignature>::try_from(body.as_slice()).unwrap();
    assert_eq!(call.subject(), &f.sender.did());
    assert_eq!(call.invocation.audience(), call.subject());
    let Some(Promised::String(request)) = call.invocation.arguments().get("request") else {
        panic!("the request travels as one string");
    };
    let request: Request = serde_json::from_str(request).unwrap();
    let authority = bs58::decode(request.authority.unwrap()).into_vec().unwrap();
    let authority = InvocationChain::<AnySignature>::try_from(authority.as_slice()).unwrap();
    assert_eq!(authority.subject(), &f.space.did());
    assert_eq!(authority.invocation.audience(), authority.subject());
}

/// Tabs still running a release from before the audience had to be the
/// subject address the service in both invocations, and keep working. Any
/// other audience is refused in either, and creates no mailbox.
#[dialog_common::test]
async fn personal_management_accepts_the_subject_or_the_service_as_audience() {
    let f = Fixture::new().await;
    let slot = Slot {
        space: f.space.did(),
        inviter: f.sender.did(),
    };
    let path = grant(&f, &f.sender, vec!["use".into()]).await;
    let owner = Actor::new(&f.sender, Some(&path)).await;
    let (account, space) = (f.sender.did(), f.space.did());
    let (service, stranger) = (f.service.did(), f.mallory.did());

    assert!(matches!(
        owner.manage_to(&f, &slot, get(), &stranger, &space).await,
        Err(InvitationError::Forbidden(Refusal::Audience))
    ));
    assert!(matches!(
        owner.manage_to(&f, &slot, get(), &account, &stranger).await,
        Err(InvitationError::Forbidden(Refusal::Authority))
    ));
    assert!(
        f.store
            .personal(space.as_str(), account.as_str())
            .await
            .unwrap()
            .is_none()
    );

    owner
        .manage_to(&f, &slot, get(), &service, &service)
        .await
        .unwrap();
    owner
        .manage_to(&f, &slot, get(), &account, &space)
        .await
        .unwrap();
}

#[dialog_common::test]
async fn personal_rotation_drains_once_across_devices_and_delivers_after_restart() {
    let mut f = Fixture::new().await;
    f.enroll(&f.carol, "carol@example.com", true).await;
    let path = grant(&f, &f.sender, vec!["use".into()]).await;
    let a = Actor::new(&f.sender, Some(&path)).await;
    let b = Actor::new(&f.sender, Some(&path)).await;
    let recipient = Actor::new(&f.carol, None).await;
    let late = Actor::new(&f.mallory, None).await;
    let slot = Slot {
        space: f.space.did(),
        inviter: f.sender.did(),
    };
    let link = a.manage(&f, &slot, get()).await.link.unwrap();
    let url = link.url(&"https://tonk.example".parse().unwrap()).unwrap();
    let token = Link::parse(&url).unwrap().token;
    assert_eq!(b.manage(&f, &slot, get()).await.link.unwrap().token, token);
    let other = Slot {
        space: f.space.did(),
        inviter: f.mallory.did(),
    };
    let other_path = grant(&f, &f.mallory, vec![]).await;
    let inviter = Actor::new(&f.mallory, Some(&other_path)).await;
    let unaffected = inviter.manage(&f, &other, get()).await.link.unwrap().token;
    assert!(inviter.send(&f, &slot, get()).await.is_err());
    assert!(recipient.send(&f, &slot, claim(&unaffected)).await.is_err());
    for _ in 0..2 {
        assert_eq!(
            recipient.send(&f, &slot, claim(&token)).await.unwrap(),
            json!({"status":"pending"})
        );
    }
    let queued = a.prepare(&f, &slot, &recipient.root).await;
    let stale = a.settle(&queued, &slot, &recipient.root).await;
    let frozen = b.manage(&f, &slot, Action::Freeze { generation: 1 }).await;
    assert!(frozen.frozen && frozen.link.is_none());
    assert!(late.send(&f, &slot, claim(&token)).await.is_err());
    assert!(
        b.send(&f, &slot, Action::Rotate { generation: 1 })
            .await
            .is_err()
    );
    assert!(a.send(&f, &slot, stale).await.is_err());
    let prepared = b.prepare(&f, &slot, &recipient.root).await;
    let settlement = b.settle(&prepared, &slot, &recipient.root).await;
    let accepted = b.manage(&f, &slot, settlement).await;
    assert_eq!(accepted.issued.len(), 1);
    f.store = SqliteStore::open(&f.directory.path().join("control.sqlite")).unwrap();
    let replaced = a.manage(&f, &slot, Action::Rotate { generation: 1 }).await;
    assert!(
        b.send(&f, &slot, Action::Rotate { generation: 1 })
            .await
            .is_err()
    );
    assert_eq!(
        inviter.manage(&f, &other, get()).await.link.unwrap().token,
        unaffected
    );
    let new = replaced.link.unwrap().token;
    assert_ne!(token, new);
    assert!(late.send(&f, &slot, claim(&token)).await.is_err());
    assert!(recipient.send(&f, &slot, claim(&token)).await.is_err());
    let result = recipient.send(&f, &slot, Action::Poll).await.unwrap();
    assert_eq!(result["status"], "confirmed");
    let chain = decode(result["grant"].as_str().unwrap()).unwrap();
    assert_eq!(chain.audience(), &recipient.root);
    assert!(
        chain
            .proof_cids()
            .starts_with(b.path.as_ref().unwrap().proof_cids())
    );
    let blocked = a
        .manage(
            &f,
            &slot,
            Action::Block {
                revision: replaced.revision,
                account: recipient.root.clone(),
            },
        )
        .await;
    assert_eq!(blocked.blocked, std::slice::from_ref(&recipient.root));
    assert!(recipient.send(&f, &slot, claim(&new)).await.is_err());
    assert!(recipient.send(&f, &slot, Action::Poll).await.is_err());
    assert_eq!(
        late.send(&f, &slot, claim(&new)).await.unwrap()["status"],
        "pending"
    );
}

#[dialog_common::test]
async fn personal_preserves_scope_and_rejects_stale_authority() {
    let f = Fixture::new().await;
    let slot = Slot {
        space: f.space.did(),
        inviter: f.sender.did(),
    };
    let read = grant(&f, &f.sender, Scope::Read.command()).await;
    let reader = Actor::new(&f.sender, Some(&read)).await;
    assert!(reader.send(&f, &slot, get()).await.is_err());
    let path = grant(&f, &f.sender, vec![]).await;
    let owner = Actor::new(&f.sender, Some(&path)).await;
    let recipient = Actor::new(&f.mallory, None).await;
    let expires = Some(f.now + 600);
    let link = owner
        .manage(
            &f,
            &slot,
            Action::Get {
                scope: Scope::Read,
                expires,
            },
        )
        .await
        .link
        .unwrap();
    recipient.send(&f, &slot, claim(&link.token)).await.unwrap();
    let mut queued = owner.prepare(&f, &slot, &recipient.root).await;
    queued.scope = Scope::Write;
    let widened = owner.settle(&queued, &slot, &recipient.root).await;
    assert!(owner.send(&f, &slot, widened).await.is_err());
    queued.scope = Scope::Read;
    let good = owner.settle(&queued, &slot, &recipient.root).await;
    owner.manage(&f, &slot, good).await;
    let value = recipient.send(&f, &slot, Action::Poll).await.unwrap();
    let chain = decode(value["grant"].as_str().unwrap()).unwrap();
    assert_eq!(chain.ability(), "/use/get");
    assert_eq!(chain.expiration().map(|e| e.to_unix()), expires);
    // A second reset preserves even the exact bytes of an already
    // delivered grant and the original signed deadline.
    owner
        .manage(&f, &slot, Action::Freeze { generation: 1 })
        .await;
    owner
        .manage(&f, &slot, Action::Rotate { generation: 1 })
        .await;
    assert_eq!(
        value,
        recipient.send(&f, &slot, Action::Poll).await.unwrap()
    );
    // The KV index still says yes. The synchronous fence must win.
    f.store
        .fence(&path.proof_cids()[0].to_string(), slot.space.as_str())
        .await
        .unwrap();
    assert!(owner.send(&f, &slot, get()).await.is_err());
}

#[dialog_common::test]
async fn personal_revoked_member_cannot_return_via_saved_link() {
    let f = Fixture::new().await;
    let slot = Slot {
        space: f.space.did(),
        inviter: f.sender.did(),
    };
    let path = grant(&f, &f.sender, vec![]).await;
    let owner = Actor::new(&f.sender, Some(&path)).await;
    let recipient = Actor::new(&f.mallory, None).await;
    let link = owner.manage(&f, &slot, get()).await.link.unwrap();
    recipient.send(&f, &slot, claim(&link.token)).await.unwrap();
    let queued = owner.prepare(&f, &slot, &recipient.root).await;
    let issue = owner.settle(&queued, &slot, &recipient.root).await;
    owner.manage(&f, &slot, issue).await;
    let value = recipient.send(&f, &slot, Action::Poll).await.unwrap();
    let chain = decode(value["grant"].as_str().unwrap()).unwrap();
    let leaf = chain.proof_cids().last().unwrap();
    let revoke = tonk_identity::revocation::mint_root_revocation(f.space.clone(), &chain, leaf)
        .await
        .unwrap();
    crate::revoke::record(&f.store, &f.revocations.0, &revoke)
        .await
        .unwrap();
    let fresh = Actor::new(&f.mallory, None).await;
    assert!(fresh.send(&f, &slot, claim(&link.token)).await.is_err());
    assert!(fresh.send(&f, &slot, Action::Poll).await.is_err());
    let impact = owner.manage(&f, &slot, Action::Inspect).await;
    assert!(impact.pending.is_empty());
    assert_eq!(impact.issued.len(), 1);
}

#[dialog_common::test]
async fn personal_rotation_discards_a_withdrawn_device_before_signing() {
    let f = Fixture::new().await;
    let slot = Slot {
        space: f.space.did(),
        inviter: f.sender.did(),
    };
    let path = grant(&f, &f.sender, vec![]).await;
    let owner = Actor::new(&f.sender, Some(&path)).await;
    let recipient = Actor::new(&f.mallory, None).await;
    let link = owner.manage(&f, &slot, get()).await.link.unwrap();
    recipient.send(&f, &slot, claim(&link.token)).await.unwrap();
    owner
        .manage(&f, &slot, Action::Freeze { generation: 1 })
        .await;
    f.store
        .fence(
            &recipient.identity.proof_cids()[0].to_string(),
            recipient.root.as_str(),
        )
        .await
        .unwrap();
    let impact = owner.prepare(&f, &slot, &recipient.root).await;
    assert!(impact.prepared.is_none() && impact.pending.is_empty() && impact.issued.is_empty());
    assert_eq!(impact.declined, std::slice::from_ref(&recipient.root));
    let reset = owner
        .manage(&f, &slot, Action::Rotate { generation: 1 })
        .await;
    assert_eq!(reset.generation, 2);
}

#[dialog_common::test]
async fn personal_poll_rechecks_device_fences_and_reports_checker_outages() {
    use dialog_ucan_core::revocation::{RevocationChecker, RevocationMatch, RevocationSelector};
    struct Offline;
    impl RevocationChecker for Offline {
        type Error = std::io::Error;
        async fn query(
            &self,
            _: RevocationSelector<'_>,
        ) -> Result<Option<RevocationMatch>, Self::Error> {
            Err(std::io::Error::other("offline"))
        }
    }
    let f = Fixture::new().await;
    let slot = Slot {
        space: f.space.did(),
        inviter: f.sender.did(),
    };
    let path = grant(&f, &f.sender, vec![]).await;
    let owner = Actor::new(&f.sender, Some(&path)).await;
    let recipient = Actor::new(&f.mallory, None).await;
    let second = Actor::new(&f.mallory, None).await;
    let link = owner.manage(&f, &slot, get()).await.link.unwrap();
    recipient.send(&f, &slot, claim(&link.token)).await.unwrap();
    let queued = owner.prepare(&f, &slot, &recipient.root).await;
    let request = Device {
        account: &second.root,
        signer: &second.signer,
        identity: Some(&second.identity),
    }
    .request(slot.clone(), Action::Poll, None)
    .await
    .unwrap();
    f.store
        .fence(
            &second.identity.proof_cids()[0].to_string(),
            second.root.as_str(),
        )
        .await
        .unwrap();
    owner
        .manage(
            &f,
            &slot,
            owner.settle(&queued, &slot, &recipient.root).await,
        )
        .await;
    let mut endpoint = f.service();
    endpoint.now = Timestamp::now().to_unix();
    assert!(matches!(
        endpoint.handle(&request).await,
        Err(InvitationError::Forbidden(_))
    ));
    assert_eq!(
        recipient.send(&f, &slot, Action::Poll).await.unwrap()["status"],
        "confirmed"
    );
    let unavailable = InvitationService {
        store: &f.store,
        email: &f.email,
        service: &f.service,
        service_seed: &f.seed,
        origin: "https://tonk.example",
        now: endpoint.now,
        revocations: &Offline,
    };
    assert!(matches!(
        unavailable.handle(&request).await,
        Err(InvitationError::Unavailable)
    ));
}
