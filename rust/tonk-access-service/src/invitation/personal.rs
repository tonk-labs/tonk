//! The primary database orders claims, confirmation, exclusion and cutoff.
//! No roster data or invitation-derived authority is accepted here.
use super::*;
use crate::store::{SubscriptionKind, personal::Commit};
use InvitationError::*;
use dialog_ucan_core::{revocation::RevocationSelector, subject::Subject};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use tonk_invite::personal::{Action, Impact, Link, Request, Scope, Slot};

type Call = InvocationChain<AnySignature>;
type Guards = Vec<(String, String)>;

#[derive(Serialize, Deserialize)]
struct Pending {
    guards: Guards,
    // Submission authenticates the request once. Device authority itself
    // must still be current when we prepare and publish the grant.
    expires: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct Mailbox {
    token: String,
    generation: u32,
    frozen: bool,
    scope: Scope,
    expires: Option<u64>,
    // Pin the authority up to the account, allowing another device of
    // that account to finish the exact same operation.
    prefix: Vec<String>,
    pending: BTreeMap<String, Pending>,
    prepared: Option<(String, String)>,
    declined: BTreeSet<String>,
    issued: BTreeMap<String, String>,
    blocked: BTreeSet<String>,
}

fn token() -> Result<String, InvitationError> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| Unavailable)?;
    Ok(hex::encode(bytes))
}

fn forbidden() -> InvitationError {
    Forbidden(Refusal::Authority)
}

// Match dialog's per-link revoker set. The extra SQL check covers
// withdrawals that have not reached the KV verifier yet.
fn guards(call: &Call, deadline: &mut u64) -> Result<Guards, InvitationError> {
    let mut result = vec![];
    let mut principals = Vec::new();
    for cid in call.proofs() {
        let grant = call.delegation(cid).ok_or(Invalid)?;
        if let Some(end) = grant.expiration() {
            *deadline = (*deadline).min(end.to_unix());
        }
        principals.push(grant.issuer().to_string());
        for principal in principals
            .iter()
            .cloned()
            .chain([grant.audience().to_string()])
        {
            result.push((cid.to_string(), principal));
        }
    }
    Ok(result)
}

fn identity(call: &Call) -> Result<(), InvitationError> {
    match call.proofs().as_slice() {
        [] if call.issuer() == call.subject() => Ok(()),
        [cid] => {
            let device = call.delegation(cid).ok_or(Invalid)?;
            if device.subject() != &Subject::Any
                || device.issuer() != call.subject()
                || device.audience() != call.issuer()
                || !device.command().0.is_empty()
                || !device.policy().is_empty()
            {
                return Err(forbidden());
            }
            Ok(())
        }
        _ => Err(forbidden()),
    }
}

fn did(value: &str) -> Result<Did, InvitationError> {
    value.parse().map_err(|_| Unavailable)
}

impl Mailbox {
    fn impact(&self, slot: Slot, revision: u32, now: u64) -> Result<Value, InvitationError> {
        let link = (!self.frozen && self.expires.is_none_or(|e| e > now)).then(|| Link {
            slot,
            token: self.token.clone(),
        });
        let issued = self
            .issued
            .iter()
            .map(|(account, bytes)| {
                let grant = decode(bytes)?;
                Ok((
                    did(account)?,
                    grant.proof_cids().last().ok_or(Unavailable)?.to_string(),
                ))
            })
            .collect::<Result<_, InvitationError>>()?;
        serde_json::to_value(Impact {
            revision,
            generation: self.generation,
            link,
            frozen: self.frozen,
            pending: self
                .pending
                .keys()
                .map(|k| did(k))
                .collect::<Result<_, _>>()?,
            prepared: None,
            declined: self
                .declined
                .iter()
                .map(|k| did(k))
                .collect::<Result<_, _>>()?,
            issued,
            blocked: self
                .blocked
                .iter()
                .map(|k| did(k))
                .collect::<Result<_, _>>()?,
            scope: self.scope,
            expires: self.expires,
        })
        .map_err(|_| Unavailable)
    }
}

impl<S: Store + InvitationStore, E: InvitationEmailSender, R: RevocationChecker + ConditionalSync>
    InvitationService<'_, S, E, R>
{
    async fn live_guards(&self, guards: &Guards) -> Result<(), InvitationError> {
        if self
            .store
            .denied(&serde_json::to_string(guards).map_err(|_| Invalid)?)
            .await
            .map_err(|_| Unavailable)?
        {
            return Err(forbidden());
        }
        Ok(())
    }

    // Delivery may happen long after settlement. A revoked grant is a
    // tombstone for readmission, never a reason to mint a replacement.
    async fn check_grant(&self, chain: &DelegationChain) -> Result<Guards, InvitationError> {
        if chain.expiration().is_some_and(|e| e.to_unix() <= self.now) {
            return Err(Gone);
        }
        let mut guards = vec![];
        let mut principals = vec![];
        for proof in chain.proofs() {
            principals.push(proof.issuer().clone());
            principals.push(proof.audience().clone());
            let cid = proof.to_cid();
            if self
                .revocations
                .query(RevocationSelector::new(cid, &principals))
                .await
                .map_err(|_| Unavailable)?
                .is_some()
            {
                return Err(forbidden());
            }
            guards.extend(principals.iter().map(|p| (cid.to_string(), p.to_string())));
            principals.pop();
        }
        self.live_guards(&guards).await?;
        Ok(guards)
    }

    // A claim may have arrived before an older KV withdrawal became
    // visible. Recheck both sources before signing and publishing. Only
    // definite withdrawals can discard a claim, never a lookup failure.
    async fn withdrawn(&self, pending: &Pending) -> Result<bool, InvitationError> {
        if self
            .store
            .denied(&serde_json::to_string(&pending.guards).map_err(|_| Invalid)?)
            .await
            .map_err(|_| Unavailable)?
        {
            return Ok(true);
        }
        for (target, principal) in &pending.guards {
            let cid = target.parse().map_err(|_| Unavailable)?;
            if self
                .revocations
                .query(RevocationSelector::new(cid, &[did(principal)?]))
                .await
                .map_err(|_| Unavailable)?
                .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn management(
        &self,
        account: &Call,
        slot: &Slot,
        encoded: &str,
    ) -> Result<(Call, Vec<String>, Option<u64>), InvitationError> {
        if account.subject() != &slot.inviter {
            return Err(forbidden());
        }
        let bytes = bs58::decode(encoded).into_vec().map_err(|_| Invalid)?;
        let path = Call::try_from(bytes.as_slice()).map_err(|_| Invalid)?;
        let expiry = path.invocation.expiration().ok_or(Invalid)?.to_unix();
        if path.issuer() != account.issuer()
            || path.subject() != &slot.space
            || path.invocation.audience() != &self.service.did()
            || path.command().0 != ["use", "personal-invite"]
            || !path.arguments().is_empty()
            || expiry <= self.now
            || expiry > self.now + 300
            || !path.proofs().ends_with(account.proofs())
        {
            return Err(forbidden());
        }
        self.verify(&path, Refusal::Grant).await?;
        let prefix = &path.proofs()[..path.proofs().len() - account.proofs().len()];
        let last = path
            .delegation(prefix.last().ok_or(Invalid)?)
            .ok_or(Invalid)?;
        if last.audience() != &slot.inviter {
            return Err(forbidden());
        }
        let mut end = None;
        for cid in path.proofs() {
            let proof = path.delegation(cid).ok_or(Invalid)?;
            if !proof.policy().is_empty()
                || !(proof.command().0.is_empty() || proof.command().0 == ["use"])
            {
                return Err(forbidden());
            }
            end = end
                .into_iter()
                .chain(proof.expiration().map(|e| e.to_unix()))
                .min();
        }
        let prefix = prefix.iter().map(ToString::to_string).collect();
        Ok((path, prefix, end))
    }

    pub(super) async fn personal(
        &self,
        call: &Call,
        payload: &str,
        mut deadline: u64,
    ) -> Result<Value, InvitationError> {
        identity(call)?;
        let Request {
            slot,
            action,
            authority,
        } = serde_json::from_str(payload).map_err(|_| Invalid)?;
        let caller = call.subject().as_str();
        let space = slot.space.as_str();
        let inviter = slot.inviter.as_str();
        let mut checks = guards(call, &mut deadline)?;
        let subscription = self
            .store
            .consumer(space)
            .await
            .map_err(|_| Unavailable)?
            .ok_or(Forbidden(Refusal::NotHosted))?;
        if subscription.deleted_at.is_some()
            || subscription.expires_at.is_some()
            || subscription.kind != SubscriptionKind::Space
        {
            return Err(Forbidden(Refusal::NotHosted));
        }
        let snapshot = self
            .store
            .personal(space, inviter)
            .await
            .map_err(|_| Unavailable)?;
        // Check after the read, including recovery on a second device.
        self.live_guards(&checks).await?;
        let revision = snapshot.as_ref().map_or(0, |s| s.revision);
        let next = revision.checked_add(1).ok_or(Limited)?;
        let loaded: Option<Mailbox> = snapshot
            .map(|s| serde_json::from_str::<Option<Mailbox>>(&s.state))
            .transpose()
            .map(Option::flatten)
            .map_err(|_| Unavailable)?;
        let mut active = caller.to_owned();
        let mut state;
        let response;
        match action {
            Action::Claim { .. } | Action::Poll => {
                state = loaded.ok_or(Gone)?;
                if authority.is_some() || caller == inviter || state.blocked.contains(caller) {
                    return Err(forbidden());
                }
                // Recovery uses Poll. A closed token must never look
                // usable, even to an account with a surviving grant.
                if let Action::Claim { token } = &action
                    && (state.frozen || token != &state.token)
                {
                    return Err(Gone);
                }
                if let Some(grant) = state.issued.get(caller) {
                    self.check_grant(&decode(grant)?).await?;
                    return Ok(json!({"status":"confirmed","grant":grant}));
                }
                if state.expires.is_some_and(|e| e <= self.now) {
                    return Err(Gone);
                }
                if state.pending.contains_key(caller) {
                    return Ok(json!({"status":"pending"}));
                }
                if matches!(action, Action::Poll) {
                    return Err(Gone);
                }
                if state.pending.len() >= 128 {
                    return Err(Limited);
                }
                state.declined.remove(caller);
                let expires = call
                    .proofs()
                    .iter()
                    .filter_map(|cid| call.delegation(cid)?.expiration().map(|e| e.to_unix()))
                    .min();
                state.pending.insert(
                    caller.into(),
                    Pending {
                        guards: checks.clone(),
                        expires,
                    },
                );
                response = json!({"status":"pending"});
            }
            _ => {
                let (path, prefix, ceiling) = self
                    .management(call, &slot, &authority.ok_or(Invalid)?)
                    .await?;
                deadline = deadline.min(path.invocation.expiration().ok_or(Invalid)?.to_unix());
                checks.extend(guards(&path, &mut deadline)?);
                self.live_guards(&checks).await?;
                state = match loaded {
                    Some(m) => {
                        if prefix != m.prefix {
                            return Err(forbidden());
                        }
                        if matches!(action, Action::Get { .. } | Action::Inspect) {
                            return m.impact(slot, revision, self.now);
                        }
                        m
                    }
                    None => {
                        let Action::Get { scope, expires } = action else {
                            return Err(Gone);
                        };
                        let expires = expires.into_iter().chain(ceiling).min();
                        if expires.is_some_and(|e| e <= self.now || e > 253402300799) {
                            return Err(Invalid);
                        }
                        Mailbox {
                            token: token()?,
                            generation: 1,
                            frozen: false,
                            scope,
                            expires,
                            prefix,
                            pending: Default::default(),
                            prepared: None,
                            declined: Default::default(),
                            issued: Default::default(),
                            blocked: Default::default(),
                        }
                    }
                };
                let previous = state.prepared.take();
                match action {
                    Action::Prepare {
                        revision: seen,
                        account,
                    } if seen == revision => {
                        let id = account.to_string();
                        let pending = state.pending.get(&id).ok_or(Conflict)?;
                        let revoked = self.withdrawn(pending).await?;
                        let customer = self.store.customer(&id).await.map_err(|_| Unavailable)?;
                        if revoked
                            || pending.expires.is_some_and(|e| e <= self.now)
                            || customer.is_none_or(|c| c.status != CustomerStatus::Active)
                        {
                            state.pending.remove(&id);
                            state.declined.insert(id);
                        } else {
                            checks.extend(pending.guards.clone());
                            deadline = deadline.min(pending.expires.unwrap_or(deadline));
                            active = id.clone();
                            state.prepared = Some((id, call.issuer().to_string()));
                        }
                    }
                    Action::Get { .. } => {}
                    Action::Freeze { generation } if generation == state.generation => {
                        if state.frozen {
                            return state.impact(slot, revision, self.now);
                        }
                        state.frozen = true;
                    }
                    Action::Settle {
                        revision: seen,
                        grant,
                    } if seen == revision => {
                        let chain = decode(&grant)?;
                        let leaf = chain.proofs().last().ok_or(Invalid)?;
                        let recipient = leaf.audience().as_str();
                        if previous != Some((recipient.to_owned(), call.issuer().to_string())) {
                            return Err(Conflict);
                        }
                        let pending = state.pending.remove(recipient).ok_or(Conflict)?;
                        deadline = deadline.min(pending.expires.unwrap_or(deadline));
                        active = recipient.to_owned();
                        if chain.proof_cids().split_last().ok_or(Invalid)?.1 != path.proofs()
                            || leaf.issuer() != call.issuer()
                            || leaf.subject() != &Subject::Specific(slot.space.clone())
                            || leaf.command().0 != state.scope.command()
                            || !leaf.policy().is_empty()
                            || leaf.not_before().is_some()
                            || leaf.expiration().map(|t| t.to_unix()) != state.expires
                            || tonk_invite::inviter(&chain).map_err(|_| Invalid)?.as_ref()
                                != Some(&slot.inviter)
                            || tonk_invite::home_address(&chain)
                                .map_err(|_| Invalid)?
                                .is_none_or(|u| u.origin().ascii_serialization() != self.origin)
                        {
                            return Err(forbidden());
                        }
                        leaf.verify_signature(&DidKeyResolver)
                            .await
                            .map_err(|_| forbidden())?;
                        checks.extend(self.check_grant(&chain).await?);
                        if self.withdrawn(&pending).await? {
                            return Err(forbidden());
                        }
                        checks.extend(pending.guards);
                        if self
                            .store
                            .customer(recipient)
                            .await
                            .map_err(|_| Unavailable)?
                            .is_none_or(|c| c.status != CustomerStatus::Active)
                        {
                            return Err(Unconfirmed);
                        }
                        state.issued.insert(recipient.into(), grant);
                    }
                    Action::Rotate { generation }
                        if generation == state.generation
                            && state.frozen
                            && state.pending.is_empty() =>
                    {
                        state.generation = generation.checked_add(1).ok_or(Limited)?;
                        state.token = token()?;
                        state.frozen = false;
                    }
                    Action::Block {
                        revision: seen,
                        account,
                    } if seen == revision => {
                        let id = account.to_string();
                        if state.pending.remove(&id).is_none() && !state.issued.contains_key(&id) {
                            return Err(Conflict);
                        }
                        state.blocked.insert(id);
                    }
                    _ => return Err(Conflict),
                }
                let mut impact = state.impact(slot.clone(), next, self.now)?;
                if let Some((recipient, _)) = &state.prepared {
                    impact["prepared"] = json!(recipient);
                }
                response = impact;
            }
        }
        deadline = deadline.min(state.expires.unwrap_or(deadline));
        let state = serde_json::to_string(&state).map_err(|_| Unavailable)?;
        if state.len() > 1_000_000 {
            return Err(Limited);
        }
        let guards = serde_json::to_string(&checks).map_err(|_| Unavailable)?;
        if !self
            .store
            .publish(Commit {
                space,
                inviter,
                expected: revision,
                active: &active,
                state: &state,
                guards: &guards,
                deadline,
            })
            .await
            .map_err(|_| Unavailable)?
        {
            return Err(Conflict);
        }
        Ok(response)
    }
}
