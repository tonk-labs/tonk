//! The `/ucan/revoke` command.
//!
//! Arrives at the one `/ucan/` endpoint like everything else, and is
//! answered before the presign path: it writes to the revocation index
//! rather than reading from it, so it is not a storage authorization.
//!
//! First verify the signed revocation and its historical witnesses, then
//! check that we hold the affected subject's data. An already-recorded
//! fact is idempotent. Recording a new fact additionally requires current
//! invocation authority whose proofs have not themselves been revoked.

use dialog_capability::Did;
use dialog_common::ConditionalSync;
use dialog_credentials::DidKeyResolver;
use dialog_ucan_core::{ContainerError, Environment, InvocationChain, VerificationContext};
use dialog_varsig::AnySignature;
use tonk_account::customer::{RegistrationError, RevokeReceipt};
use tonk_identity::revocation::{VerifyError, verify};

use crate::revocation::checker::IndexedRevocations;
use crate::revocation::index::RevocationIndex;
use crate::store::{Store, StoreError};

/// The command path, as it appears in an invocation.
pub const REVOKE_COMMAND: [&str; 2] = ["ucan", "revoke"];

/// Whether a container carries a revocation, without verifying it.
///
/// `None` on any parse failure or another command, so the caller falls
/// through to the paths that own those.
pub fn is_revocation(container_bytes: &[u8]) -> bool {
    use dialog_ucan_core::{Container, Invocation};
    use dialog_varsig::AnySignature;

    let Ok(container) = Container::from_bytes(container_bytes) else {
        return false;
    };
    let tokens = container.into_tokens();
    let Some(first) = tokens.first() else {
        return false;
    };
    let Ok(invocation) = serde_ipld_dagcbor::from_slice::<Invocation<AnySignature>>(first) else {
        return false;
    };
    let segments: Vec<&str> = invocation.command().0.iter().map(String::as_str).collect();
    segments.as_slice() == REVOKE_COMMAND
}

fn internal(error: StoreError) -> RegistrationError {
    RegistrationError::Internal {
        message: error.to_string(),
    }
}

/// A revocation [`record`] accepted.
pub struct Revoked {
    /// What the service answers with.
    pub receipt: RevokeReceipt,
    /// The space whose grant was withdrawn, whose watches must now be
    /// checked again before they are told anything.
    pub space: Did,
}

/// Verify a revocation and record it, answering with its receipt. See
/// [`record`].
pub async fn revoke<S: Store, I: RevocationIndex + ConditionalSync>(
    store: &S,
    index: &I,
    container: &[u8],
) -> Result<RevokeReceipt, RegistrationError> {
    record(store, index, container)
        .await
        .map(|revoked| revoked.receipt)
}

/// Verify a revocation and record it.
///
/// The consumer-row check is deliberately not the provisioning gate.
/// That gate asks who is paying; the question here is whether we hold
/// anything this revocation could protect. So a customer who is merely
/// unactivated, suspended, or over limit may still revoke: revocation
/// answers a compromised key, which is exactly when a bill may also be
/// unpaid. A subject we never registered, or one whose data we already
/// purged, is refused — otherwise the index is an open write surface.
pub async fn record<S: Store, I: RevocationIndex + ConditionalSync>(
    store: &S,
    index: &I,
    container: &[u8],
) -> Result<Revoked, RegistrationError> {
    let verified = verify(container).await.map_err(|error| match error {
        VerifyError::Malformed(message) => RegistrationError::Invalid { message },
        VerifyError::Unauthorized(message) => RegistrationError::Unauthorized { message },
    })?;

    // The consumer question is about the capability being withdrawn, not
    // about who is withdrawing it: "do we hold data this revocation could
    // protect". Those became different DIDs once `sub` started naming the
    // revoker, and asking the old one would look up a device rather than
    // the space whose data is at stake.
    let subject = verified.subject.to_string();
    // Nothing here to protect, and an unbounded write surface if we
    // accepted it. A purged space leaves no row, so this covers one we
    // deleted as well as one we never held.
    if store
        .consumer(verified.revoked_subject.as_ref())
        .await
        .map_err(internal)?
        .is_none()
    {
        return Err(RegistrationError::UnknownConsumer);
    }

    let already_recorded = index
        .subjects(&verified.target_cid)
        .await
        .map_err(|error| RegistrationError::Internal {
            message: error.to_string(),
        })?
        .contains(&subject);
    if !already_recorded {
        // Historical `pth` witnesses may already be revoked. Only the
        // invocation's current `prf` authorizes a new write to the index.
        // The ordinary chain verifier walks those proofs, not the witness
        // pool. A valid replay needs no new authority or index mutation.
        let chain = InvocationChain::<AnySignature>::try_from(container).map_err(|error| {
            RegistrationError::Internal {
                message: error.to_string(),
            }
        })?;
        let checker = IndexedRevocations(index);
        let environment = Environment::new(chain.proof_store(), DidKeyResolver, &checker);
        chain
            .verify(&VerificationContext::new(&environment))
            .await
            .map_err(|error| match error {
                ContainerError::Revoked { .. } => RegistrationError::Unauthorized {
                    message: "revocation authority has been withdrawn".into(),
                },
                other => RegistrationError::Internal {
                    message: other.to_string(),
                },
            })?;
    }

    // A failed KV write can be retried. Never acknowledge withdrawal
    // while a stale admission writer can still commit against this proof.
    store
        .fence(&verified.target_cid, &subject)
        .await
        .map_err(internal)?;

    let recorded = if already_recorded {
        // A fact recorded before documents were kept gains its document
        // from a replay. The container verified above, so it is evidence
        // of exactly this fact.
        let kept = index
            .document(&verified.target_cid, &subject)
            .await
            .map_err(|error| RegistrationError::Internal {
                message: error.to_string(),
            })?;
        if kept.is_none() {
            index
                .record(&verified.target_cid, &subject, container)
                .await
                .map_err(|error| RegistrationError::Internal {
                    message: error.to_string(),
                })?;
        }
        false
    } else {
        index
            .record(&verified.target_cid, &subject, container)
            .await
            .map_err(|error| RegistrationError::Internal {
                message: error.to_string(),
            })?
    };

    Ok(Revoked {
        receipt: RevokeReceipt {
            revoked: verified
                .target_cid
                .parse()
                .map_err(|error| RegistrationError::Internal {
                    message: format!("verified target CID does not re-parse: {error}"),
                })?,
            subject: verified.subject,
            recorded,
        },
        space: verified.revoked_subject,
    })
}

#[cfg(all(test, feature = "helpers", not(target_arch = "wasm32")))]
mod tests {
    use dialog_credentials::Ed25519Signer;
    use dialog_varsig::Principal;

    use std::collections::BTreeSet;

    use super::*;
    use crate::revocation::index::MemoryRevocationIndex;
    use crate::store::Enrollment;
    use crate::store::sqlite::SqliteStore;
    use crate::store::{SIGNUP_PLAN, SubscriptionKind};

    /// A space, a device it granted, and a revocation of that grant
    /// signed by the space itself.
    async fn revocation() -> (Ed25519Signer, Vec<u8>) {
        let space = Ed25519Signer::import(&[21u8; 32]).await.expect("space key");
        let device = Ed25519Signer::import(&[22u8; 32])
            .await
            .expect("device key");
        let grant = tonk_identity::delegation::mint_device_delegation(space.clone(), &device.did())
            .await
            .expect("grant");
        let target = grant.proof_cids()[0];
        let bytes = tonk_identity::revocation::mint_root_revocation(space.clone(), &grant, &target)
            .await
            .expect("revocation");
        (space, bytes)
    }

    /// A store holding `subject` as a consumer in `state`.
    async fn store_holding(subject: &str) -> SqliteStore {
        let store = SqliteStore::in_memory().expect("in-memory store");
        store
            .enroll_customer(Enrollment {
                did: subject,
                email: "holder@example.com",
                plan: SIGNUP_PLAN,
                ledger: subject,
                custody: &format!("{}-custody", subject),
                now: 0,
                expires_at: u64::MAX,
            })
            .await
            .expect("customer");
        store
            .add_subscription(subject, subject, 0, SubscriptionKind::Space)
            .await
            .expect("consumer");
        store
    }

    #[dialog_common::test]
    async fn it_records_a_revocation_for_a_subject_we_hold() {
        let (space, bytes) = revocation().await;
        let subject = space.did().to_string();
        let store = store_holding(&subject).await;
        let index = MemoryRevocationIndex::default();

        let receipt = revoke(&store, &index, &bytes).await.expect("recorded");
        assert_eq!(receipt.subject, space.did());
        assert!(receipt.recorded);

        // And it is the fact the chain walk will find on the next presign.
        assert!(
            index
                .revoked_by_any(
                    &receipt.revoked.to_string(),
                    &BTreeSet::from([subject.clone()])
                )
                .await
                .unwrap()
        );
        // With the signed revocation kept, so a refusal can carry it.
        assert_eq!(
            index
                .document(&receipt.revoked.to_string(), &subject)
                .await
                .unwrap(),
            Some(bytes)
        );
    }

    #[dialog_common::test]
    async fn it_keeps_the_document_a_replay_brings_for_a_bare_fact() {
        // A revocation recorded before documents were kept is a fact with
        // no evidence. Presenting the revocation again supplies it.
        let (space, bytes) = revocation().await;
        let subject = space.did().to_string();
        let store = store_holding(&subject).await;
        let index = MemoryRevocationIndex::default();
        let target = tonk_identity::revocation::verify(&bytes)
            .await
            .expect("the artifact verifies")
            .target_cid;
        index.record(&target, &subject, b"").await.unwrap();

        let receipt = revoke(&store, &index, &bytes).await.expect("replayed");
        assert!(!receipt.recorded, "the fact itself was already there");
        assert_eq!(
            index.document(&target, &subject).await.unwrap(),
            Some(bytes)
        );
    }

    #[dialog_common::test]
    async fn it_answers_a_replay_without_recording_twice() {
        // Revocation is idempotent, so presenting the same artifact
        // again succeeds and says it changed nothing.
        let (space, bytes) = revocation().await;
        let store = store_holding(space.did().as_ref()).await;
        let index = MemoryRevocationIndex::default();

        assert!(revoke(&store, &index, &bytes).await.unwrap().recorded);
        assert!(!revoke(&store, &index, &bytes).await.unwrap().recorded);
    }

    #[dialog_common::test]
    async fn it_asks_the_consumer_question_about_the_revoked_capability() {
        // `sub` names the revoker, so the consumer lookup cannot use it:
        // that would ask whether a DEVICE is a paying consumer, when the
        // question is whether we hold data for the SPACE whose grant is
        // being withdrawn. The two were one field until recently, and the
        // lookup silently followed the wrong one.
        //
        // Here the space is a registered consumer and the revoker is not,
        // so a lookup keyed on the revoker would refuse a revocation that
        // must be accepted.
        // The DEVICE revokes its own grant, so revoker and revoked subject
        // are different principals — which is what makes this able to tell
        // the two lookups apart at all.
        let space = Ed25519Signer::import(&[31u8; 32]).await.expect("space key");
        let device = Ed25519Signer::import(&[32u8; 32])
            .await
            .expect("device key");
        let grant = tonk_identity::delegation::mint_device_delegation(space.clone(), &device.did())
            .await
            .expect("grant");
        let target = grant.proof_cids()[0];
        let bytes =
            tonk_identity::revocation::mint_root_revocation(device.clone(), &grant, &target)
                .await
                .expect("revocation");

        let verified = tonk_identity::revocation::verify(&bytes)
            .await
            .expect("the artifact verifies");
        assert_eq!(verified.subject, device.did(), "the device is revoking");
        assert_eq!(
            verified.revoked_subject,
            space.did(),
            "a device grant is a powerline, so its subject is its issuer"
        );

        // Only the space is a consumer. A lookup keyed on the revoker
        // would refuse this.
        let store = store_holding(space.did().as_ref()).await;
        let index = MemoryRevocationIndex::default();
        revoke(&store, &index, &bytes)
            .await
            .expect("the space is a consumer, so this must be accepted");
    }

    #[dialog_common::test]
    async fn it_refuses_a_subject_we_never_registered() {
        // Nothing here to protect, and accepting would leave the index
        // open to anyone with a keypair.
        let (_, bytes) = revocation().await;
        let store = SqliteStore::in_memory().expect("in-memory store");
        let index = MemoryRevocationIndex::default();

        assert!(matches!(
            revoke(&store, &index, &bytes).await,
            Err(RegistrationError::UnknownConsumer)
        ));
    }

    /// A purged space leaves no row, so a revocation about it is
    /// refused for the same reason as one about a space we never held:
    /// there is nothing left for it to protect, and recording it would
    /// be an unbounded write surface.
    #[dialog_common::test]
    async fn it_refuses_a_subject_whose_data_we_purged() {
        let (space, bytes) = revocation().await;
        let store = store_holding(space.did().as_ref()).await;
        store
            .mark_consumer_deleting(space.did().as_ref(), 1)
            .await
            .expect("deletion begins");
        store
            .finish_consumer_deletion(space.did().as_ref())
            .await
            .expect("the row goes with the data");
        let index = MemoryRevocationIndex::default();

        assert!(matches!(
            revoke(&store, &index, &bytes).await,
            Err(RegistrationError::UnknownConsumer)
        ));
    }

    #[dialog_common::test]
    async fn it_accepts_a_revocation_from_a_customer_who_never_activated() {
        // The consumer row is the question, not the billing gate: a
        // compromised key is exactly when a bill may also be unpaid.
        let (space, bytes) = revocation().await;
        let subject = space.did().to_string();
        let store = SqliteStore::in_memory().expect("in-memory store");
        store
            .enroll_customer(Enrollment {
                did: &subject,
                email: "pending@example.com",
                plan: SIGNUP_PLAN,
                ledger: &subject,
                custody: &format!("{}-custody", subject),
                now: 0,
                expires_at: u64::MAX,
            })
            .await
            .expect("customer stays Registered");
        store
            .add_subscription(&subject, &subject, 0, SubscriptionKind::Space)
            .await
            .expect("consumer");
        let index = MemoryRevocationIndex::default();

        assert!(revoke(&store, &index, &bytes).await.unwrap().recorded);
    }

    #[dialog_common::test]
    async fn it_refuses_a_container_that_is_not_a_revocation() {
        let (space, _) = revocation().await;
        let store = store_holding(space.did().as_ref()).await;
        let index = MemoryRevocationIndex::default();

        assert!(revoke(&store, &index, b"not a container").await.is_err());
    }

    #[dialog_common::test]
    async fn it_recognizes_a_revocation_container() {
        let (_, bytes) = revocation().await;
        assert!(is_revocation(&bytes));
        assert!(!is_revocation(b"not a container"));
    }
}
