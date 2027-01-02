//! Request-only personal links. No URL-derived key has space authority.
use anyhow::{Result, ensure};
use dialog_credentials::Signer;
use dialog_ucan_core::{
    DelegationBuilder, DelegationChain, InvocationBuilder, InvocationChain, promise::Promised,
    subject::Subject, time::Timestamp,
};
use dialog_varsig::Did;
use serde::{Deserialize, Serialize};
use url::Url;

/// A mailbox belongs to one account in one space.
#[derive(Clone, Serialize, Deserialize)]
pub struct Slot {
    /// Space DID.
    pub space: Did,
    /// Inviting account DID.
    pub inviter: Did,
}

/// This version deliberately cannot grant administrator authority.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    /// Read content.
    Read,
    /// Read and write content.
    Write,
}

impl Scope {
    /// UCAN command segments.
    pub fn command(self) -> Vec<String> {
        match self {
            Self::Read => vec!["use".into(), "get".into()],
            Self::Write => vec!["use".into()],
        }
    }
}

/// A personal URL fragment, treated as a bearer secret.
#[derive(Clone, Serialize, Deserialize)]
pub struct Link {
    /// Destination.
    pub slot: Slot,
    /// Random request token.
    pub token: String,
}

impl Link {
    /// Keep the secret out of server logs.
    pub fn url(&self, origin: &Url) -> Result<Url> {
        let mut url = origin.join("/join")?;
        url.set_fragment(Some(&format!(
            "personal-v1={}",
            bs58::encode(serde_json::to_vec(self)?).into_string()
        )));
        Ok(url)
    }

    /// Parse only the new format. The caller selects a trusted service.
    pub fn parse(url: &Url) -> Result<Self> {
        let body = url
            .fragment()
            .and_then(|f| f.strip_prefix("personal-v1="))
            .ok_or_else(|| anyhow::anyhow!("not a personal link"))?;
        ensure!(body.len() <= 2048, "oversize link");
        Ok(serde_json::from_slice(&bs58::decode(body).into_vec()?)?)
    }
}

/// One signed mailbox operation.
#[derive(Serialize, Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
pub enum Action {
    /// Fetch pending claims without creating a link.
    Inspect,
    /// Check a queued claim and order the decision before signing.
    Prepare {
        /// Exact queue revision.
        revision: u32,
        /// Pending recipient.
        account: Did,
    },
    /// Get the current link or create one if absent.
    Get {
        /// Initial grant scope.
        scope: Scope,
        /// Optional Unix deadline in seconds.
        expires: Option<u64>,
    },
    /// Submit an authenticated request without acquiring provisional access.
    Claim {
        /// Link token.
        token: String,
    },
    /// Recover the caller's own pending or confirmed result.
    Poll,
    /// Stop new claims against this generation.
    Freeze {
        /// Reviewed generation.
        generation: u32,
    },
    /// Store an inviter-issued grant for one queued account.
    Settle {
        /// Exact snapshot signed against.
        revision: u32,
        /// Base58 delegation container.
        grant: String,
    },
    /// Replace a frozen, drained link.
    Rotate {
        /// Reviewed generation.
        generation: u32,
    },
    /// Prevent readmission through this slot, even after rotation.
    Block {
        /// Reviewed mailbox revision.
        revision: u32,
        /// Account to remove.
        account: Did,
    },
}

/// The signed request payload.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Target slot.
    pub slot: Slot,
    /// Exact operation.
    pub action: Action,
    /// A separate proof of write access from the same signer for management.
    pub authority: Option<String>,
}

/// Device credentials used to sign a mailbox request.
pub struct Device<'a> {
    /// Account DID.
    pub account: &'a Did,
    /// Device signer.
    pub signer: &'a Signer,
    /// Root to device delegation, absent for a root signer.
    pub identity: Option<&'a DelegationChain>,
    /// Access service DID.
    pub service: &'a Did,
}

impl Device<'_> {
    /// Produce a CBOR container for POST /ucan/. Management requires the
    /// complete space path through this account and device.
    pub async fn request(
        &self,
        slot: Slot,
        action: Action,
        path: Option<&DelegationChain>,
    ) -> Result<Vec<u8>> {
        let expiry = Timestamp::five_minutes_from_now();
        let authority = if let Some(path) = path {
            let call = InvocationBuilder::new()
                .issuer(self.signer.clone())
                .audience(self.service)
                .subject(&slot.space)
                .command(vec!["use".into(), "personal-invite".into()])
                .expiration(expiry)
                .proofs(path.proof_cids().to_vec())
                .try_build()
                .await?;
            Some(
                bs58::encode(InvocationChain::new(call, path.export().collect()).to_bytes()?)
                    .into_string(),
            )
        } else {
            None
        };
        let payload = serde_json::to_string(&Request {
            slot,
            action,
            authority,
        })?;
        let call = InvocationBuilder::new()
            .issuer(self.signer.clone())
            .audience(self.service)
            .subject(self.account)
            .command(vec!["personal-invite".into()])
            .expiration(expiry)
            .arguments([("request".to_owned(), Promised::String(payload))].into())
            .proofs(
                self.identity
                    .map(|p| p.proof_cids().to_vec())
                    .unwrap_or_default(),
            )
            .try_build()
            .await?;
        Ok(InvocationChain::new(
            call,
            self.identity
                .map(|p| p.export().collect())
                .unwrap_or_default(),
        )
        .to_bytes()?)
    }
}

/// An authenticated inviter snapshot. Counts describe this slot alone.
#[derive(Serialize, Deserialize)]
pub struct Impact {
    /// Increases with every write.
    pub revision: u32,
    /// Changes only on replacement.
    pub generation: u32,
    /// Absent while frozen or expired.
    pub link: Option<Link>,
    /// True after the durable cutoff.
    pub frozen: bool,
    /// Exact account queue.
    pub pending: Vec<Did>,
    /// Only present after a successful pre-signing check.
    pub prepared: Option<Did>,
    /// Claims discarded because their account or device was no longer valid.
    pub declined: Vec<Did>,
    /// Account and grant CID for each issued path, including blocked paths
    /// that may still require UCAN revocation.
    pub issued: Vec<(Did, String)>,
    /// Denied re-entry through this inviter.
    pub blocked: Vec<Did>,
    /// Grant ceiling.
    pub scope: Scope,
    /// Effective expiration (Unix seconds).
    pub expires: Option<u64>,
}

impl Impact {
    /// Sign one queued grant on the inviter's device. Submit exclusively
    /// to the mailbox. Never deliver speculative grants to recipients.
    pub async fn settlement(
        &self,
        slot: &Slot,
        signer: &Signer,
        path: &DelegationChain,
        recipient: &Did,
        remote: &Url,
    ) -> Result<Action> {
        ensure!(
            self.prepared.as_ref() == Some(recipient) && self.pending.contains(recipient),
            "account was not prepared"
        );
        let mut meta = crate::home_address_meta(remote);
        meta.extend(crate::inviter_meta(&slot.inviter));
        let mut builder = DelegationBuilder::new()
            .issuer(signer.clone())
            .subject(Subject::Specific(slot.space.clone()))
            .audience(recipient)
            .command(self.scope.command())
            .meta(meta);
        if let Some(end) = self.expires {
            let deadline = Timestamp::try_from(i128::from(end))?;
            ensure!(deadline > Timestamp::now(), "expired");
            builder = builder.expiration(deadline);
        }
        let grant = path.push(builder.try_build().await?)?;
        Ok(Action::Settle {
            revision: self.revision,
            grant: bs58::encode(grant.to_bytes()?).into_string(),
        })
    }
}

/// A successful claim does not imply a successful join. Only a confirmed
/// grant can enter the ordinary authenticated sync flow.
#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum Admission {
    /// Persist the slot and poll after the inviter comes online.
    Pending,
    /// Issued grant. Verify and sync before reporting access to the user.
    Confirmed {
        /// Base58 container.
        grant: String,
    },
}

impl Admission {
    /// Bind delivery to the requested space, account, inviter and home.
    /// The upstream remains authoritative for withdrawal and sync.
    pub async fn receive(
        self,
        slot: &Slot,
        account: &Did,
        remote: &Url,
    ) -> Result<Option<crate::Invite>> {
        let Self::Confirmed { grant } = self else {
            return Ok(None);
        };
        let bytes = bs58::decode(grant).into_vec()?;
        let chain = DelegationChain::try_from(bytes.as_slice())?;
        ensure!(
            chain.subject() == Some(&slot.space)
                && chain.audience() == account
                && crate::inviter(&chain)?.as_ref() == Some(&slot.inviter)
                && crate::home_address(&chain)?.as_ref() == Some(remote),
            "misdirected delivery"
        );
        for proof in chain.proofs() {
            proof
                .verify_signature(&dialog_credentials::DidKeyResolver)
                .await?;
        }
        let invite =
            crate::Invite::new(chain, crate::InviteAudience::Scoped, Some(remote.clone())).await?;
        ensure!(!invite.is_expired(), "expired grant");
        Ok(Some(invite))
    }
}

/// The transport must use the trusted access service, reject HTTP errors,
/// and never log or forward request bodies. On error resume against the
/// original generation; a successful rotation cannot be repeated by retry.
impl Device<'_> {
    /// Fetch a fresh queue and issue each pending account's grant. With
    /// a generation, freeze first and rotate only once the queue is empty.
    pub async fn sync<F, Fut>(
        &self,
        slot: &Slot,
        path: &DelegationChain,
        remote: &Url,
        rotate: Option<u32>,
        mut post: F,
    ) -> Result<Impact>
    where
        F: FnMut(Vec<u8>) -> Fut,
        Fut: Future<Output = Result<serde_json::Value>>,
    {
        ensure!(self.account == &slot.inviter, "wrong inviter");
        let mut action = match rotate {
            Some(generation) => Action::Freeze { generation },
            None => Action::Inspect,
        };
        loop {
            let preparing = matches!(action, Action::Prepare { .. });
            let finishing = matches!(action, Action::Rotate { .. });
            let request = self.request(slot.clone(), action, Some(path)).await?;
            let impact: Impact = serde_json::from_value(post(request).await?)?;
            if finishing {
                return Ok(impact);
            }
            if let Some(generation) = rotate {
                ensure!(
                    impact.generation == generation && impact.frozen,
                    "generation changed"
                );
            }
            action = if let Some(recipient) = impact.prepared.as_ref().filter(|_| preparing) {
                impact
                    .settlement(slot, self.signer, path, recipient, remote)
                    .await?
            } else if let Some(account) = impact.pending.first() {
                Action::Prepare {
                    revision: impact.revision,
                    account: account.clone(),
                }
            } else if let Some(generation) = rotate {
                Action::Rotate { generation }
            } else {
                return Ok(impact);
            };
        }
    }
}
