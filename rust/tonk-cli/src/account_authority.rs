//! Account-bound authorization and remote-dispatch boundary.

use anyhow::{Context, Result};
use dialog_capability::access::{Access, Authorize, AuthorizeError, Prove, Retain, TimeRange};
use dialog_capability::{
    Capability, Command, Effect, Fork, ForkInvocation, Policy as _, Provider, Site, SiteFork,
    Subject,
};
use dialog_common::{ConditionalSend, ConditionalSync, Held, Holds};
use dialog_effects::authority::{Attest, Identify};
use dialog_peer::{Peer, Session};
use dialog_repository::RemoteSite as Network;
use dialog_storage::provider::storage::NativeSpace;
use dialog_ucan::{Ucan, UcanAuthorization};
use dialog_ucan_core::DelegationChain;

use crate::account_session::{AccountSessionReadGuard, ActiveAccount};
use crate::space::SpaceStore;

const REMOTE_AUTHORIZATION_MARGIN_SECONDS: u64 = 60;

/// Operator wrapper that forwards local effects but exclusively owns UCAN
/// authorization and every remote network fork.
#[derive(Clone)]
pub struct AccountBoundOperator {
    inner: Peer<NativeSpace, Session>,
    profile: Peer<NativeSpace>,
    store: SpaceStore,
    require_account: bool,
    scoped_grants: Option<Vec<DelegationChain>>,
}

impl AccountBoundOperator {
    /// The operator underneath the account guard.
    ///
    /// Callers that need the concrete operator — account-state resolution
    /// opens the account repository in the same storage — reach it here
    /// rather than rebuilding one against the global install store, which
    /// would mount a different profile.
    pub fn inner(&self) -> &Peer<NativeSpace, Session> {
        &self.inner
    }

    /// Wrap a raw local operator after canonical session initialization.
    pub fn new(
        inner: Peer<NativeSpace, Session>,
        profile: Peer<NativeSpace>,
        store: SpaceStore,
        require_account: bool,
    ) -> Self {
        Self {
            inner,
            profile,
            store,
            require_account,
            scoped_grants: None,
        }
    }

    /// Whether remote work is restricted to an isolated invitation grant set.
    pub fn is_scoped(&self) -> bool {
        self.scoped_grants.is_some()
    }

    async fn authorize_scoped(
        &self,
        input: Capability<Authorize<Ucan>>,
    ) -> Result<UcanAuthorization, AuthorizeError> {
        let expected = self.scoped_grants.as_ref().expect("scoped mode checked");
        let authorization = require_current_window(input, current_unix_seconds())
            .perform(&self.inner)
            .await?;
        let chain = authorization
            .chain
            .as_ref()
            .ok_or_else(|| AuthorizeError::Malformed {
                detail: "connection authorization has no proof chain".into(),
            })?;
        let matches = expected.iter().any(|grant| {
            chain.subject() == grant.subject()
                && chain.proof_cids().len() == grant.proof_cids().len() + 1
                && chain.proof_cids().starts_with(grant.proof_cids())
                && chain.audience() == &self.inner.did()
                && chain
                    .proofs()
                    .last()
                    .is_some_and(|hop| hop.issuer() == &self.profile.did())
        });
        if !matches {
            return Err(AuthorizeError::Malformed {
                detail: "remote request is outside this connection's retained grant set".into(),
            });
        }
        Ok(authorization)
    }

    /// Persistent profile DID.
    pub fn profile_did(&self) -> dialog_varsig::Did {
        self.inner.home().clone()
    }

    /// Derived operator DID.
    pub fn did(&self) -> dialog_varsig::Did {
        self.inner.did()
    }

    /// Borrow the raw operator for credential/session initialization only.
    pub(crate) fn local(&self) -> &Peer<NativeSpace, Session> {
        &self.inner
    }

    #[cfg(feature = "integration-tests")]
    pub(crate) fn store(&self) -> &SpaceStore {
        &self.store
    }

    async fn active(
        &self,
        guard: &AccountSessionReadGuard,
    ) -> Result<ActiveAccount, AuthorizeError> {
        crate::account_session::active_guarded(&self.profile, &self.inner, guard)
            .await
            .map_err(|error| AuthorizeError::Unavailable {
                detail: error.to_string(),
            })?
            .ok_or_else(|| AuthorizeError::Malformed {
                detail: "this remote needs a Tonk account linked to this CLI, which the CLI cannot do itself any more; to work on an existing space here, import a tool invitation for it with `tonk join <URL>`".to_string(),
            })
    }

    async fn authorize_guarded(
        &self,
        input: Capability<Authorize<Ucan>>,
        guard: &AccountSessionReadGuard,
    ) -> Result<UcanAuthorization, AuthorizeError> {
        let input = require_current_window(input, current_unix_seconds());
        if !self.require_account {
            return input.perform(&self.inner).await;
        }
        // Reuse only the fresh signer/scope/duration and current
        // profile→operator session suffix. Historical account authority is
        // deliberately discarded.
        let mut authorization = input.perform(&self.inner).await?;
        let historical = authorization
            .chain
            .take()
            .ok_or_else(|| AuthorizeError::Unavailable {
                detail: "operator authorization has no session chain".to_string(),
            })?;
        // The proven chain's first issuer is the repository authority being
        // exercised. The Authorize capability's own subject is the profile
        // context, not necessarily the repository subject.
        let subject = historical.issuer().clone();
        let session =
            historical
                .proofs()
                .last()
                .cloned()
                .ok_or_else(|| AuthorizeError::Unavailable {
                    detail: "operator authorization has no session proof".to_string(),
                })?;
        if session.issuer() != &self.profile.did() || session.audience() != &self.inner.did() {
            return Err(AuthorizeError::Malformed {
                detail: "operator session proof does not match this profile".to_string(),
            });
        }

        let active = self.active(guard).await?;
        let root: dialog_varsig::Did =
            active
                .root_did
                .parse()
                .map_err(|_| AuthorizeError::Malformed {
                    detail: "active account root DID is invalid".to_string(),
                })?;
        let grant_bytes =
            hex::decode(&active.delegation_hex).map_err(|_| AuthorizeError::Malformed {
                detail: "active account grant hex is invalid".to_string(),
            })?;
        let grant = DelegationChain::try_from(grant_bytes.as_slice()).map_err(|error| {
            AuthorizeError::Malformed {
                detail: format!("active account grant is invalid: {error}"),
            }
        })?;
        if grant.proof_cids().len() != 1
            || grant.proof_cids()[0].to_string() != active.delegation_cid
            || grant.issuer() != &root
            || grant.audience() != &self.profile.did()
        {
            return Err(AuthorizeError::Malformed {
                detail: "active account grant does not match canonical session state".to_string(),
            });
        }
        grant
            .proofs()
            .next()
            .unwrap()
            .verify_signature(&dialog_credentials::DidKeyResolver)
            .await
            .map_err(|_| AuthorizeError::InvalidSignature {
                issuer: root.clone(),
            })?;

        let mut chain = if subject == root {
            grant
        } else {
            // Resolving rather than reading: a space predating this account,
            // or created by a release that stored no prefix, still has to
            // reach its own remote. Recovery is the same one every other
            // account path uses, so the authority a space syncs with is the
            // authority it gets backed up with.
            let prefix = crate::site::load_account_root_prefix_for(
                &self.profile,
                &self.inner,
                &subject,
                &root,
            )
            .await
            .map_err(|_| AuthorizeError::UnprovenSubject {
                claimed: root.clone(),
                authorized: subject.clone(),
            })?;
            let active_proof = grant.proofs().next().unwrap().clone();
            prefix
                .push(active_proof)
                .map_err(|error| AuthorizeError::Malformed {
                    detail: format!("account authority chain is invalid: {error}"),
                })?
        };
        chain = chain
            .push(session)
            .map_err(|error| AuthorizeError::Malformed {
                detail: format!("operator authority chain is invalid: {error}"),
            })?;
        authorization.chain = Some(chain);
        Ok(authorization)
    }
}

fn current_unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn require_current_window(
    input: Capability<Authorize<Ucan>>,
    now: u64,
) -> Capability<Authorize<Ucan>> {
    let subject = input.subject().clone();
    let request = Authorize::<Ucan>::of(&input);
    let margin = now.saturating_add(REMOTE_AUTHORIZATION_MARGIN_SECONDS);
    let duration = TimeRange {
        not_before: Some(
            request
                .duration
                .not_before
                .map_or(now, |bound| bound.min(now)),
        ),
        expiration: Some(
            request
                .duration
                .expiration
                .map_or(margin, |bound| bound.max(margin)),
        ),
    };
    Subject::from(subject).attenuate(Access).invoke(
        Authorize::<Ucan>::new(request.principal.clone(), request.access.clone()).during(duration),
    )
}

impl Holds for AccountBoundOperator {
    fn held(&self, key: &str) -> Option<Held> {
        self.inner.held(key)
    }

    fn hold(&self, key: String, handle: Held) {
        self.inner.hold(key, handle)
    }

    fn held_or(&self, key: &str, make: &dyn Fn() -> Held) -> Held {
        self.inner.held_or(key, make)
    }
}

impl dialog_varsig::Principal for AccountBoundOperator {
    fn did(&self) -> dialog_varsig::Did {
        self.inner.did()
    }
}

macro_rules! forward {
    ($command:ty) => {
        #[dialog_capability::provider]
        impl Provider<$command> for AccountBoundOperator
        where
            Peer<NativeSpace, Session>: Provider<$command> + ConditionalSync,
            <$command as Command>::Input: ConditionalSend,
            <$command as Command>::Output: ConditionalSend,
        {
            async fn execute(
                &self,
                input: <$command as Command>::Input,
            ) -> <$command as Command>::Output {
                <Peer<NativeSpace, Session> as Provider<$command>>::execute(&self.inner, input)
                    .await
            }
        }
    };
}

forward!(Identify);
forward!(Attest);
forward!(dialog_effects::archive::Get);
forward!(dialog_effects::archive::Put);
forward!(dialog_effects::archive::Import);
forward!(dialog_effects::blob::Read);
forward!(dialog_effects::blob::Write);
forward!(dialog_effects::blob::Import);
forward!(dialog_effects::blob::Size);
forward!(dialog_effects::credential::Load<dialog_effects::credential::Secret>);
forward!(dialog_effects::credential::Save<dialog_effects::credential::Secret>);
/// Whether the cell holds the head of a branch to check out. The list of the
/// branches is none, and going back from tonk 0.6 takes up an earlier head of
/// it, after which it has a second revision of the same version.
fn is_head(space: &str, cell: &str) -> bool {
    cell == "revision"
        && space
            .strip_prefix("branch/")
            .is_some_and(|branch| branch != dialog_repository::REGISTRY)
}

// Keep complete signed heads as they are observed or published. Dialog's
// in-tree log deliberately omits their tree roots; native checkout needs them.
#[dialog_capability::provider]
impl Provider<dialog_effects::memory::Resolve> for AccountBoundOperator {
    async fn execute(
        &self,
        input: Capability<dialog_effects::memory::Resolve>,
    ) -> Result<Option<dialog_effects::memory::Edition<Vec<u8>>>, dialog_effects::memory::MemoryError>
    {
        use dialog_effects::memory::prelude::ResolveExt as _;
        let subject = Subject::from(input.subject().clone());
        let head = is_head(input.space(), input.cell());
        let result = input.perform(&self.inner).await?;
        if head && let Some(edition) = &result {
            self.remember_head(subject, &edition.content).await;
        }
        Ok(result)
    }
}

#[dialog_capability::provider]
impl Provider<dialog_effects::memory::Publish> for AccountBoundOperator {
    async fn execute(
        &self,
        input: Capability<dialog_effects::memory::Publish>,
    ) -> Result<dialog_effects::memory::Version, dialog_effects::memory::MemoryError> {
        use dialog_effects::memory::prelude::PublishExt as _;
        let subject = Subject::from(input.subject().clone());
        let head = is_head(input.space(), input.cell());
        let bytes = head.then(|| input.content().to_vec());
        let version = input.perform(&self.inner).await?;
        if let Some(bytes) = bytes {
            self.remember_head(subject, &bytes).await;
        }
        Ok(version)
    }
}

impl AccountBoundOperator {
    async fn remember_head(&self, subject: Subject, bytes: &[u8]) {
        // Legacy/unsigned heads still need to reach the existing migration and
        // validation paths. They cannot become checkout targets.
        if let Ok(revision) = serde_ipld_dagcbor::from_slice::<dialog_repository::Revision>(bytes)
            && revision.verify().is_ok()
            && let Err(error) = crate::revisions::remember(subject, bytes, &self.inner).await
        {
            eprintln!("warning: could not retain revision for checkout: {error}");
        }
    }
}

forward!(dialog_effects::branch::Create);
forward!(dialog_effects::branch::Switch);
forward!(dialog_effects::memory::Retract);
forward!(dialog_effects::memory::List);
forward!(dialog_effects::credential::Retract<dialog_effects::credential::Secret>);
forward!(dialog_effects::peer::AddAddress);
forward!(dialog_effects::peer::SetName);
forward!(dialog_effects::peer::Find);
forward!(dialog_effects::peer::Connect);
forward!(dialog_effects::peer::RemoveAddress);
forward!(dialog_effects::peer::RemoveName);
forward!(dialog_did_web::Discover);
forward!(dialog_repository::Hydrate);
forward!(dialog_effects::archive::Load);
forward!(dialog_effects::blob::Load);
forward!(dialog_corpus::Preload);
forward!(dialog_corpus::Speculation);
forward!(dialog_search_tree::nodes::Read<dialog_corpus::tree::CorpusNode>);
forward!(dialog_search_tree::nodes::Preload<dialog_corpus::tree::CorpusNode>);
forward!(dialog_search_tree::nodes::Write<dialog_corpus::tree::CorpusNode>);
forward!(dialog_effects::space::Load);
forward!(dialog_effects::space::Create);
forward!(Prove<Ucan>);
forward!(Retain<Ucan>);

#[dialog_capability::provider]
impl Provider<Authorize<Ucan>> for AccountBoundOperator {
    async fn execute(
        &self,
        input: Capability<Authorize<Ucan>>,
    ) -> Result<UcanAuthorization, AuthorizeError> {
        if self.is_scoped() {
            return self.authorize_scoped(input).await;
        }
        let guard = crate::account_session::shared_remote_guard(&self.store)
            .await
            .map_err(|error| AuthorizeError::Unavailable {
                detail: error.to_string(),
            })?;
        self.authorize_guarded(input, &guard).await
    }
}

struct Guarded<'a> {
    operator: &'a AccountBoundOperator,
    guard: Option<&'a AccountSessionReadGuard>,
}

#[dialog_capability::provider]
impl<'a> Provider<Identify> for Guarded<'a> {
    async fn execute(&self, input: <Identify as Command>::Input) -> <Identify as Command>::Output {
        <Peer<NativeSpace, Session> as Provider<Identify>>::execute(&self.operator.inner, input)
            .await
    }
}

macro_rules! forward_guarded {
    ($command:ty) => {
        #[dialog_capability::provider]
        impl<'a> Provider<$command> for Guarded<'a>
        where
            Peer<NativeSpace, Session>: Provider<$command> + ConditionalSync,
            <$command as Command>::Input: ConditionalSend,
            <$command as Command>::Output: ConditionalSend,
        {
            async fn execute(
                &self,
                input: <$command as Command>::Input,
            ) -> <$command as Command>::Output {
                <Peer<NativeSpace, Session> as Provider<$command>>::execute(
                    &self.operator.inner,
                    input,
                )
                .await
            }
        }
    };
}

forward_guarded!(dialog_effects::credential::Load<dialog_effects::credential::Secret>);
forward_guarded!(Prove<Ucan>);

#[dialog_capability::provider]
impl<'a> Provider<Authorize<Ucan>> for Guarded<'a> {
    async fn execute(
        &self,
        input: Capability<Authorize<Ucan>>,
    ) -> Result<UcanAuthorization, AuthorizeError> {
        if self.operator.is_scoped() {
            self.operator.authorize_scoped(input).await
        } else {
            self.operator
                .authorize_guarded(input, self.guard.expect("account guard"))
                .await
        }
    }
}

trait FromAuthError {
    fn from_auth_error(error: AuthorizeError) -> Self;
}

impl<T, E: From<AuthorizeError>> FromAuthError for std::result::Result<T, E> {
    fn from_auth_error(error: AuthorizeError) -> Self {
        Err(E::from(error))
    }
}

#[dialog_capability::provider]
impl<At, Fx> Provider<Fork<At, Fx>> for AccountBoundOperator
where
    At: Site,
    At::Fork<Fx>: for<'a> SiteFork<Guarded<'a>, Site = At, Effect = Fx> + ConditionalSend,
    Fx: Effect + 'static,
    Fx::Output: FromAuthError + ConditionalSend,
    Fork<At, Fx>: ConditionalSend,
    ForkInvocation<At, Fx>: ConditionalSend,
    Network: Provider<ForkInvocation<At, Fx>> + ConditionalSync,
{
    async fn execute(&self, input: Fork<At, Fx>) -> Fx::Output {
        let guard = match if self.is_scoped() {
            Ok(None)
        } else {
            crate::account_session::shared_remote_guard(&self.store)
                .await
                .map(Some)
        } {
            Ok(guard) => guard,
            Err(error) => {
                return FromAuthError::from_auth_error(AuthorizeError::Unavailable {
                    detail: error.to_string(),
                });
            }
        };
        let env = Guarded {
            operator: self,
            guard: guard.as_ref(),
        };
        match input.authorize(&env).await {
            Ok(invocation) => invocation.perform(&Network::default()).await,
            Err(error) => FromAuthError::from_auth_error(error),
        }
    }
}

/// Wrap an already isolated invitation profile without initializing account state.
pub(crate) fn wrap_scoped(
    inner: Peer<NativeSpace, Session>,
    profile: Peer<NativeSpace>,
    store: SpaceStore,
    grants: Vec<DelegationChain>,
) -> AccountBoundOperator {
    AccountBoundOperator {
        inner,
        profile,
        store,
        require_account: false,
        scoped_grants: Some(grants),
    }
}

/// Initialize canonical session state before exposing an account-bound
/// operator.
pub async fn wrap(
    inner: Peer<NativeSpace, Session>,
    profile: Peer<NativeSpace>,
    store: SpaceStore,
    require_account: bool,
) -> Result<AccountBoundOperator> {
    if require_account {
        let guard = crate::account_session::exclusive_transition_guard(&store).await?;
        crate::account_session::ensure_initialized(&profile, &inner, &guard)
            .await
            .context("failed to initialize account-session state")?;
    }
    Ok(AccountBoundOperator::new(
        inner,
        profile,
        store,
        require_account,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dialog_capability::access::{Certificate as _, CertificateStore};
    use dialog_credentials::Ed25519Signer;
    use dialog_ucan::{Parameters, Scope, UcanCertificate, UcanDelegation, UcanProof};
    use dialog_ucan_core::command::Command as UcanCommand;
    use dialog_ucan_core::subject::Subject as UcanSubject;
    use dialog_ucan_core::time::Timestamp;
    use dialog_ucan_core::{DelegationBuilder, DelegationChain};
    use dialog_varsig::Principal as _;

    struct OrderedStore(Vec<UcanCertificate>);

    #[async_trait::async_trait]
    impl CertificateStore<Ucan> for OrderedStore {
        async fn list(
            &self,
            audience: &dialog_varsig::Did,
            subject: Option<&dialog_varsig::Did>,
        ) -> Result<Vec<UcanCertificate>, AuthorizeError> {
            Ok(self
                .0
                .iter()
                .filter(|certificate| {
                    certificate.audience() == audience && certificate.subject() == subject
                })
                .cloned()
                .collect())
        }

        async fn save(&self, _delegation: &UcanDelegation) -> Result<(), AuthorizeError> {
            Ok(())
        }

        async fn export(&self) -> Result<Vec<UcanCertificate>, AuthorizeError> {
            Ok(self.0.clone())
        }

        async fn forget(&self, _certificates: &[UcanCertificate]) -> Result<(), AuthorizeError> {
            Ok(())
        }
    }

    #[test]
    fn remote_authorization_requires_a_current_in_flight_window() {
        let resource = dialog_capability::did!("key:zResource");
        let input = Subject::from(dialog_capability::did!("key:zProfile"))
            .attenuate(Access)
            .invoke(Authorize::<Ucan>::new(
                dialog_capability::did!("key:zOperator"),
                Scope {
                    subject: UcanSubject::Specific(resource),
                    command: UcanCommand::new(vec!["storage".to_string()]),
                    parameters: Parameters::default(),
                },
            ));

        let bounded = require_current_window(input, 1_000);
        let request = Authorize::<Ucan>::of(&bounded);

        assert_eq!(request.duration.not_before, Some(1_000));
        assert_eq!(request.duration.expiration, Some(1_060));
    }

    #[dialog_common::test]
    async fn remote_authorization_skips_an_expired_historical_session() {
        let resource = Ed25519Signer::import(&[21; 32])
            .await
            .expect("resource signer should import");
        let operator = Ed25519Signer::import(&[22; 32])
            .await
            .expect("operator signer should import");
        let session = |expiration| {
            DelegationBuilder::new()
                .issuer(dialog_credentials::Signer::from(resource.clone()))
                .audience(&operator.did())
                .subject(UcanSubject::Specific(resource.did()))
                .command(vec![])
                .expiration(Timestamp::try_from(expiration as i128).unwrap())
        };
        let expired = session(900)
            .try_build()
            .await
            .expect("expired session should build");
        let fresh = session(2_000)
            .try_build()
            .await
            .expect("fresh session should build");
        let expected = fresh.to_cid();
        let store = OrderedStore(vec![UcanCertificate(expired), UcanCertificate(fresh)]);
        let input = Subject::from(resource.did())
            .attenuate(Access)
            .invoke(Authorize::<Ucan>::new(
                operator.did(),
                Scope {
                    subject: UcanSubject::Specific(resource.did()),
                    command: UcanCommand::new(vec![]),
                    parameters: Parameters::default(),
                },
            ));
        let bounded = require_current_window(input, 1_000);
        let request = Authorize::<Ucan>::of(&bounded);
        let proof_request = Prove::<Ucan>::new(request.principal.clone(), request.access.clone())
            .during(request.duration);

        let proof: UcanProof = store
            .prove(proof_request)
            .await
            .expect("a fresh session should prove access");
        let selected = DelegationChain::new(proof.proofs[0].0.clone());

        assert_eq!(selected.proof_cids()[0], expected);
    }

    /// dialog shares a branch's writer and caches through `held_or`, so two
    /// first asks through the guard must get one handle. The guard answers
    /// them under its operator's lock; looking and then holding would let
    /// both see nothing held and each make their own.
    #[dialog_common::test]
    async fn it_holds_one_handle_for_concurrent_first_asks() {
        use dialog_capability::Subject;
        use dialog_effects::storage::Directory;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};

        let temp = tempfile::tempdir().unwrap();
        let store = SpaceStore::at(temp.path().join("state"));
        let profile = crate::site::open_profile(
            format!("held-or-test-{}", rand::random::<u64>()),
            Directory::At(temp.path().join("profiles").to_string_lossy().into()),
            true,
        )
        .await
        .unwrap();
        std::fs::create_dir_all(store.account_dir()).unwrap();
        let account_dir = store.account_dir().canonicalize().unwrap();
        let inner = profile
            .session(b"tonk/held-or-test/v1")
            .space(profile.state())
            .allow(Subject::any())
            .base(Directory::At(account_dir.to_string_lossy().into()))
            .build()
            .await
            .unwrap();
        let operator = AccountBoundOperator::new(inner, profile, store, false);

        let made = AtomicUsize::new(0);
        let make = || -> Held {
            made.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(50));
            Arc::new(())
        };
        let start = Barrier::new(2);
        let handles: Vec<Held> = std::thread::scope(|scope| {
            let asks: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        operator.held_or("writer", &make)
                    })
                })
                .collect();
            asks.into_iter().map(|ask| ask.join().unwrap()).collect()
        });

        assert_eq!(made.load(Ordering::SeqCst), 1);
        assert!(Arc::ptr_eq(&handles[0], &handles[1]));
        let held = operator.inner().held("writer");
        assert!(held.is_some_and(|held| Arc::ptr_eq(&held, &handles[0])));
    }
}
