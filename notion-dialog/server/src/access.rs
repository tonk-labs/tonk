//! Who may do what in this workspace, proven by UCAN delegations.
//!
//! The workspace is a principal of its own: an Ed25519 key the server
//! keeps (`workspace.key`), whose `did:key` is the subject of every chain.
//! Everything else is a delegation that chain carries, verified with
//! dialog-ucan-core on each use:
//!
//! - **Membership**: workspace → account root. The server signs it once
//!   the account has claimed an invite. Its command is the member's level:
//!   `/` (admin), `/use` (write) or `/use/get` (read).
//! - **Device**: account root → a key a browser generated and cannot
//!   export. The account signs it in the browser, from a secret only its
//!   passkeys unlock, so the server can never mint one.
//! - **Agent**: account root → an agent's key, signed the same way, with
//!   at most write access and an expiry.
//! - **Invite**: an admin's device → a one-time invite key, whose secret is
//!   in the link's fragment. Claiming it is a delegation from that key to
//!   the new account; the server checks the whole chain and then grants
//!   the account a membership of its own, so no member's access depends on
//!   who invited them.
//!
//! A chain's command is its longest one, and every hop's command must be a
//! prefix of it, as in tonk. Revoking a grant revokes every chain through
//! it: removing a member ends their devices' sessions and their agents.
//!
//! The account secret is wrapped by each passkey's PRF (as tonk-identity
//! does) and kept here only as that ciphertext, under a custody key the
//! same PRF derives. Nothing here can sign as a member.
//!
//! State is `access.json` beside the repository: delegations, revocations
//! and wrapped secrets, none of which lets anyone act without a key the
//! server does not hold. It is kept out of the workspace so no command or
//! agent can rewrite it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail, ensure};
use dialog_credentials::{Ed25519Signer, Signer};
use dialog_ucan_core::command::Command;
use dialog_ucan_core::delegation::chain::check_chain;
use dialog_ucan_core::subject::Subject;
use dialog_ucan_core::time::Timestamp;
use dialog_ucan_core::{Delegation, DelegationBuilder};
use dialog_varsig::{AnySignature, Did, Principal as _};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::model::now_ms;

type Dlg = Delegation<AnySignature>;

/// How long a challenge can be answered.
const CHALLENGE_TTL_MS: i128 = 5 * 60 * 1000;
/// At most this many unanswered challenges are kept: anyone can ask for
/// one.
const MAX_CHALLENGES: usize = 10_000;
/// How long a browser session lasts before the device signs in again.
const SESSION_TTL_MS: i128 = 12 * 60 * 60 * 1000;

/// What a device signs to start a session.
pub const SESSION_CONTEXT: &str = "notion-dialog/session/v1";
/// What a custody key signs to store or fetch its wrapped secret.
pub const CUSTODY_CONTEXT: &str = "notion-dialog/custody/v1";
/// The HKDF info that turns an invite link's secret into its key.
pub const INVITE_CONTEXT: &str = "notion-dialog/invite/v1";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Read,
    Write,
    Admin,
}

impl Level {
    pub fn command(self) -> Vec<String> {
        match self {
            Level::Read => vec!["use".into(), "get".into()],
            Level::Write => vec!["use".into()],
            Level::Admin => vec![],
        }
    }

    fn of(command: &Command) -> Option<Level> {
        let segments: Vec<&str> = command.segments().iter().map(String::as_str).collect();
        match segments.as_slice() {
            [] => Some(Level::Admin),
            ["use"] => Some(Level::Write),
            ["use", "get"] => Some(Level::Read),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Read => "read",
            Level::Write => "write",
            Level::Admin => "admin",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Member,
    Device,
    Agent,
    Invite,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Revocation {
    pub at: i128,
    /// The member who revoked it.
    pub by: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InviteInfo {
    /// The name the inviter gave; the invitee may change it.
    pub name: String,
    /// A member the claiming account joins as, instead of a new one: a
    /// new passkey for someone already in the workspace.
    pub attach: Option<String>,
    pub claimed: Option<Claimed>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Claimed {
    pub at: i128,
    pub member: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Grant {
    pub kind: Kind,
    /// Whose grant it is: the member a membership, device or agent
    /// belongs to (an agent is a member of its own), or the member who
    /// made an invite.
    pub member: String,
    /// The delegation, DAG-CBOR in base64url.
    pub delegation: String,
    /// The grant this one is delegated under.
    pub parent: Option<String>,
    pub issued: i128,
    /// A device's description or an agent's name.
    pub label: Option<String>,
    pub invite: Option<InviteInfo>,
    pub revoked: Option<Revocation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Custody {
    /// The account secret, wrapped by a passkey's PRF (base64url).
    pub envelope: String,
    pub created: i128,
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    /// The member who claimed the workspace first; never removable.
    owner: Option<String>,
    /// Every grant by its delegation's CID.
    grants: BTreeMap<String, Grant>,
    /// Wrapped account secrets by custody DID.
    custody: BTreeMap<String, Custody>,
}

/// A principal acting now: a browser's device or an agent, with the
/// chain that lets it.
#[derive(Clone, Debug)]
pub struct Session {
    pub member: String,
    /// The account root the chain runs through.
    pub account: String,
    /// The device or agent key.
    pub principal: String,
    pub level: Level,
    pub agent: bool,
    /// The CIDs of the chain's grants, root first.
    chain: Vec<String>,
    expires: Option<i128>,
}

/// What claiming an invite will do, once checked.
pub struct ClaimPlan {
    pub invite: String,
    pub level: Level,
    pub name: String,
    pub attach: Option<String>,
    pub owner: bool,
    claim: Arc<Dlg>,
}

impl Grant {
    /// A grant of `kind` for `member`, delegated under `parent`; `add`
    /// fills in the delegation.
    fn under(kind: Kind, member: &str, parent: &str) -> Self {
        Self {
            kind,
            member: member.to_string(),
            delegation: String::new(),
            parent: Some(parent.to_string()),
            issued: now_ms(),
            label: None,
            invite: None,
            revoked: None,
        }
    }
}

impl ClaimPlan {
    /// The account the claim is for.
    pub fn account(&self) -> String {
        self.claim.audience().to_string()
    }
}

struct Inner {
    state: State,
    parsed: HashMap<String, Arc<Dlg>>,
    verified: HashSet<String>,
    challenges: HashMap<String, i128>,
    sessions: HashMap<String, Session>,
    /// The bootstrap invite while the workspace has no owner: its key's
    /// DID and the workspace's delegation to it, never saved.
    bootstrap: Option<(String, String, Arc<Dlg>)>,
}

pub struct Access {
    path: PathBuf,
    workspace: Signer,
    did: Did,
    inner: Mutex<Inner>,
}

pub fn encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub fn decode(text: &str) -> Result<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text.trim())
        .context("not base64url")
}

fn parse(bytes: &[u8]) -> Result<Dlg> {
    serde_ipld_dagcbor::from_slice(bytes).map_err(|e| anyhow!("not a UCAN delegation: {e}"))
}

fn secret_token() -> String {
    let bytes: [u8; 32] = rand::random();
    encode(&bytes)
}

fn hash(text: &str) -> String {
    dialog_common::Blake3Hash::hash(text.as_bytes())
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// HKDF-SHA256 with no salt, 32 bytes, as the browser derives keys.
pub fn hkdf(ikm: &[u8], info: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    hkdf::Hkdf::<sha2::Sha256>::new(None, ikm)
        .expand(info.as_bytes(), &mut out)
        .expect("32 bytes is a valid HKDF length");
    out
}

/// The Ed25519 public key a `did:key` names.
fn public_key(did: &str) -> Result<ed25519_dalek::VerifyingKey> {
    let encoded = did
        .strip_prefix("did:key:z")
        .ok_or_else(|| anyhow!("not a did:key: {did}"))?;
    let bytes = base58_decode(encoded)?;
    ensure!(
        bytes.len() == 34 && bytes[0] == 0xed && bytes[1] == 0x01,
        "not an Ed25519 did:key"
    );
    let key: [u8; 32] = bytes[2..].try_into().expect("32 bytes");
    ed25519_dalek::VerifyingKey::from_bytes(&key).context("not an Ed25519 key")
}

fn base58_decode(text: &str) -> Result<Vec<u8>> {
    const ALPHABET: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    let zeros = text.bytes().take_while(|&c| c == b'1').count();
    let mut bytes: Vec<u8> = Vec::new();
    for c in text.bytes() {
        let mut carry = ALPHABET
            .iter()
            .position(|&a| a == c)
            .ok_or_else(|| anyhow!("not base58"))? as u32;
        for b in bytes.iter_mut() {
            carry += (*b as u32) * 58;
            *b = (carry & 0xff) as u8;
            carry >>= 8;
        }
        while carry > 0 {
            bytes.push((carry & 0xff) as u8);
            carry >>= 8;
        }
    }
    let mut out = vec![0u8; zeros];
    out.extend(bytes.iter().rev());
    Ok(out)
}

/// Check `signature` (base64url) is `did`'s over `context` and `fields`,
/// joined by newlines, as the browser's `signChallenge` makes it.
pub fn verify_signed(did: &str, signature: &str, context: &str, fields: &[&str]) -> Result<()> {
    use ed25519_dalek::Verifier as _;
    let key = public_key(did)?;
    let bytes: [u8; 64] = decode(signature)?
        .try_into()
        .map_err(|_| anyhow!("a signature is 64 bytes"))?;
    let mut message = context.to_string();
    for f in fields {
        message.push('\n');
        message.push_str(f);
    }
    key.verify(
        message.as_bytes(),
        &ed25519_dalek::Signature::from_bytes(&bytes),
    )
    .map_err(|_| anyhow!("the signature does not verify"))
}

impl Inner {
    fn grant(&self, cid: &str) -> Option<&Grant> {
        self.state.grants.get(cid)
    }

    fn delegation(&mut self, cid: &str) -> Result<Arc<Dlg>> {
        if let Some(d) = self.parsed.get(cid) {
            return Ok(d.clone());
        }
        if let Some((_, bcid, d)) = &self.bootstrap
            && bcid == cid
        {
            return Ok(d.clone());
        }
        let grant = self
            .state
            .grants
            .get(cid)
            .ok_or_else(|| anyhow!("no grant {cid}"))?;
        let d = Arc::new(parse(&decode(&grant.delegation)?)?);
        self.parsed.insert(cid.to_string(), d.clone());
        Ok(d)
    }

    /// The live grant of `kind` delegated to `audience`, newest first.
    fn grants_to(&self, kind: Kind, audience: &str) -> Vec<String> {
        let mut found: Vec<(&String, &Grant)> = self
            .state
            .grants
            .iter()
            .filter(|(_, g)| g.kind == kind && g.revoked.is_none())
            .filter(|(cid, _)| {
                self.parsed
                    .get(*cid)
                    .is_some_and(|d| d.audience().as_str() == audience)
            })
            .collect();
        found.sort_by_key(|(_, g)| std::cmp::Reverse(g.issued));
        found.into_iter().map(|(c, _)| c.clone()).collect()
    }

    /// The chain of grants ending at `cid`, root first.
    fn chain(&self, cid: &str) -> Result<Vec<String>> {
        let mut out = vec![cid.to_string()];
        let mut at = cid.to_string();
        while let Some(parent) = self.grant(&at).and_then(|g| g.parent.clone()) {
            ensure!(out.len() < 8, "a chain too long");
            out.push(parent.clone());
            at = parent;
        }
        out.reverse();
        Ok(out)
    }

    fn revoked(&self, chain: &[String]) -> bool {
        chain
            .iter()
            .any(|cid| self.grant(cid).is_some_and(|g| g.revoked.is_some()))
    }
}

impl Access {
    /// Open the access state in `dir`, making the workspace key on first
    /// use.
    pub async fn open(dir: &str) -> Result<Self> {
        let dir = PathBuf::from(dir);
        let key_path = dir.join("workspace.key");
        let seed: [u8; 32] = match std::fs::read(&key_path) {
            Ok(bytes) => bytes
                .try_into()
                .map_err(|_| anyhow!("{} is not a 32-byte key", key_path.display()))?,
            Err(_) => {
                let seed: [u8; 32] = rand::random();
                write_private(&key_path, &seed)?;
                seed
            }
        };
        let workspace = Signer::from(Ed25519Signer::import(&seed).await?);
        let did = workspace.did();
        let path = dir.join("access.json");
        let state: State = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("reading access.json")?,
            Err(_) => State::default(),
        };
        let mut inner = Inner {
            state,
            parsed: HashMap::new(),
            verified: HashSet::new(),
            challenges: HashMap::new(),
            sessions: HashMap::new(),
            bootstrap: None,
        };
        let cids: Vec<String> = inner.state.grants.keys().cloned().collect();
        for cid in cids {
            inner.delegation(&cid)?;
        }
        Ok(Self {
            path,
            workspace,
            did,
            inner: Mutex::new(inner),
        })
    }

    pub fn workspace(&self) -> String {
        self.did.to_string()
    }

    fn save(&self, state: &State) -> Result<()> {
        write_private(&self.path, &serde_json::to_vec_pretty(state)?)
    }

    pub async fn owner(&self) -> Option<String> {
        self.inner.lock().await.state.owner.clone()
    }

    /// Let the link secret `code` claim the workspace as its owner while
    /// it has none. Kept in memory only.
    pub async fn bootstrap(&self, code: &str) -> Result<()> {
        let mut inner = self.inner.lock().await;
        if inner.state.owner.is_some() {
            return Ok(());
        }
        let key =
            Signer::from(Ed25519Signer::import(&hkdf(code.as_bytes(), INVITE_CONTEXT)).await?);
        let d: Dlg = DelegationBuilder::new()
            .issuer(self.workspace.clone())
            .audience(&key.did())
            .subject(Subject::Specific(self.did.clone()))
            .command(Level::Admin.command())
            .try_build()
            .await?;
        let cid = d.to_cid().to_string();
        inner.bootstrap = Some((key.did().to_string(), cid, Arc::new(d)));
        Ok(())
    }

    /// A single-use challenge for the next signed request.
    pub async fn challenge(&self) -> String {
        let mut inner = self.inner.lock().await;
        let now = now_ms();
        inner
            .challenges
            .retain(|_, at| now - *at < CHALLENGE_TTL_MS);
        if inner.challenges.len() >= MAX_CHALLENGES {
            // Under a flood, drop the oldest half rather than grow.
            let mut ages: Vec<i128> = inner.challenges.values().copied().collect();
            ages.sort_unstable();
            let cutoff = ages[ages.len() / 2];
            inner.challenges.retain(|_, at| *at > cutoff);
        }
        let nonce = secret_token();
        inner.challenges.insert(nonce.clone(), now);
        nonce
    }

    fn spend(inner: &mut Inner, nonce: &str) -> Result<()> {
        match inner.challenges.remove(nonce) {
            Some(at) if now_ms() - at < CHALLENGE_TTL_MS => Ok(()),
            _ => bail!("the challenge has expired; try again"),
        }
    }

    /// Verify the chain of grants ending at `leaf` (plus `extra`, a hop
    /// below it not yet granted): signatures, linkage to the workspace,
    /// time, revocation and commands. The chain's level and expiry.
    async fn verify(
        &self,
        inner: &mut Inner,
        chain: &[String],
        extra: Option<&Arc<Dlg>>,
    ) -> Result<(Level, Option<i128>)> {
        ensure!(!inner.revoked(chain), "this access has been revoked");
        let mut hops: Vec<Arc<Dlg>> = Vec::new();
        for cid in chain {
            hops.push(inner.delegation(cid)?);
        }
        if let Some(extra) = extra {
            hops.push(extra.clone());
        }
        for hop in &hops {
            let cid = hop.to_cid().to_string();
            if inner.verified.contains(&cid) {
                continue;
            }
            hop.verify_signature(&dialog_credentials::DidKeyResolver)
                .await
                .map_err(|e| anyhow!("a delegation's signature does not verify: {e}"))?;
            inner.verified.insert(cid);
        }
        check_chain(
            hops.iter().map(|h| h.as_ref()),
            &self.did,
            Some(Timestamp::now()),
        )
        .map_err(|e| anyhow!("the delegation chain does not hold: {e}"))?;
        let longest = hops
            .iter()
            .map(|h| h.command())
            .max_by_key(|c| c.segments().len())
            .ok_or_else(|| anyhow!("an empty chain"))?;
        ensure!(
            hops.iter().all(|h| longest.starts_with(h.command())),
            "the chain's commands do not narrow one another"
        );
        let level = Level::of(longest).ok_or_else(|| anyhow!("an unknown command {longest}"))?;
        let expires = hops
            .iter()
            .filter_map(|h| h.expiration())
            .map(|t| t.to_unix() as i128 * 1000)
            .min();
        Ok((level, expires))
    }

    /// The live membership of `account` and its member.
    async fn membership(&self, inner: &mut Inner, account: &str) -> Result<(String, String)> {
        let cid = inner
            .grants_to(Kind::Member, account)
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("this account is not a member of the workspace"))?;
        let member = inner
            .grant(&cid)
            .map(|g| g.member.clone())
            .unwrap_or_default();
        Ok((cid, member))
    }

    /// The level and member of `account`, if it is a member.
    pub async fn account(&self, account: &str) -> Option<(String, Level)> {
        let mut inner = self.inner.lock().await;
        let (cid, member) = self.membership(&mut inner, account).await.ok()?;
        let (level, _) = self.verify(&mut inner, &[cid], None).await.ok()?;
        Some((member, level))
    }

    /// Check a claim of the invite whose key is `invite`: `claim` is that
    /// key's delegation to the claiming account.
    pub async fn plan_claim(&self, invite: &str, claim: &[u8]) -> Result<ClaimPlan> {
        let claim = Arc::new(parse(claim)?);
        ensure!(
            claim.issuer().as_str() == invite,
            "the claim is not signed by the invite's key"
        );
        let mut inner = self.inner.lock().await;
        let bootstrap = inner
            .bootstrap
            .as_ref()
            .filter(|(did, _, _)| did == invite)
            .map(|(_, cid, _)| cid.clone());
        let (chain, name, attach, owner) = match bootstrap {
            Some(cid) => (vec![cid], String::new(), None, true),
            None => {
                let cid = inner
                    .grants_to(Kind::Invite, invite)
                    .into_iter()
                    .next()
                    .ok_or_else(|| {
                        anyhow!("this invite link has been used, revoked or never existed")
                    })?;
                let grant = inner.grant(&cid).cloned().expect("listed");
                let info = grant.invite.clone().unwrap_or(InviteInfo {
                    name: String::new(),
                    attach: None,
                    claimed: None,
                });
                ensure!(info.claimed.is_none(), "this invite link has been used");
                (inner.chain(&cid)?, info.name, info.attach, false)
            }
        };
        let (level, _) = self
            .verify(&mut inner, &chain, Some(&claim))
            .await
            .context("this invite link no longer works")?;
        Ok(ClaimPlan {
            invite: invite.to_string(),
            level,
            name,
            attach,
            owner,
            claim,
        })
    }

    /// Grant the account `plan` was checked for a membership as `member`.
    /// The membership's CID.
    pub async fn complete_claim(&self, plan: &ClaimPlan, member: &str) -> Result<String> {
        let account = plan.claim.audience().clone();
        let mut inner = self.inner.lock().await;
        if plan.owner {
            ensure!(
                inner.state.owner.is_none() && inner.bootstrap.is_some(),
                "this workspace has been claimed"
            );
        } else {
            let cid = inner
                .grants_to(Kind::Invite, &plan.invite)
                .into_iter()
                .next()
                .ok_or_else(|| anyhow!("this invite link has been revoked"))?;
            let grant = inner.state.grants.get_mut(&cid).expect("listed");
            let info = grant.invite.as_mut().expect("an invite");
            ensure!(info.claimed.is_none(), "this invite link has been used");
            info.claimed = Some(Claimed {
                at: now_ms(),
                member: member.to_string(),
            });
        }
        let d: Dlg = DelegationBuilder::new()
            .issuer(self.workspace.clone())
            .audience(&account)
            .subject(Subject::Specific(self.did.clone()))
            .command(plan.level.command())
            .try_build()
            .await?;
        let cid = d.to_cid().to_string();
        inner.state.grants.insert(
            cid.clone(),
            Grant {
                kind: Kind::Member,
                member: member.to_string(),
                delegation: encode(d.encoded()),
                parent: None,
                issued: now_ms(),
                label: None,
                invite: None,
                revoked: None,
            },
        );
        inner.parsed.insert(cid.clone(), Arc::new(d));
        if plan.owner {
            inner.state.owner = Some(member.to_string());
            inner.bootstrap = None;
        }
        self.save(&inner.state)?;
        Ok(cid)
    }

    /// Record `grant`, whose delegation is `d`, after checking the chain
    /// it makes under its parent.
    async fn add(
        &self,
        inner: &mut Inner,
        d: Dlg,
        mut grant: Grant,
    ) -> Result<(String, Level, Option<i128>)> {
        let cid = d.to_cid().to_string();
        let d = Arc::new(d);
        let parent = grant
            .parent
            .clone()
            .expect("a delegated grant has a parent");
        let chain = inner.chain(&parent)?;
        let (level, expires) = self.verify(inner, &chain, Some(&d)).await?;
        if !inner.state.grants.contains_key(&cid) {
            grant.delegation = encode(d.encoded());
            inner.state.grants.insert(cid.clone(), grant);
            inner.parsed.insert(cid.clone(), d);
            self.save(&inner.state)?;
        }
        Ok((cid, level, expires))
    }

    /// Start a session for a device: `delegation` (base64url, optional
    /// once the server has it) is its account's delegation to it, and
    /// `signature` its signature over the challenge.
    pub async fn sign_in(
        &self,
        device: &str,
        delegation: Option<&str>,
        label: Option<String>,
        nonce: &str,
        signature: &str,
    ) -> Result<(String, Session)> {
        let mut inner = self.inner.lock().await;
        Self::spend(&mut inner, nonce)?;
        verify_signed(
            device,
            signature,
            SESSION_CONTEXT,
            &[self.did.as_str(), nonce],
        )?;
        if let Some(delegation) = delegation {
            let d = parse(&decode(delegation)?)?;
            ensure!(
                d.audience().as_str() == device,
                "the delegation is not to this device"
            );
            let (parent, member) = self.membership(&mut inner, d.issuer().as_str()).await?;
            let grant = Grant {
                label,
                ..Grant::under(Kind::Device, &member, &parent)
            };
            self.add(&mut inner, d, grant).await?;
        }
        let cid = inner
            .grants_to(Kind::Device, device)
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("this device is not signed in to the workspace"))?;
        let session = self.session_for(&mut inner, &cid, false).await?;
        let now = now_ms();
        inner
            .sessions
            .retain(|_, s| s.expires.is_none_or(|e| e > now));
        let token = secret_token();
        inner.sessions.insert(hash(&token), session.clone());
        Ok((token, session))
    }

    async fn session_for(&self, inner: &mut Inner, cid: &str, agent: bool) -> Result<Session> {
        let chain = inner.chain(cid)?;
        let (level, expires) = self.verify(inner, &chain, None).await?;
        let member_grant = inner.grant(&chain[0]).cloned().expect("in the chain");
        let leaf = inner.grant(cid).cloned().expect("in the chain");
        let account = inner.delegation(&chain[0])?.audience().to_string();
        let principal = inner.delegation(cid)?.audience().to_string();
        let now = now_ms();
        let session_end = now + SESSION_TTL_MS;
        Ok(Session {
            member: if agent {
                leaf.member
            } else {
                member_grant.member
            },
            account,
            principal,
            level,
            agent,
            chain,
            expires: Some(match expires {
                Some(e) if agent => e,
                Some(e) => e.min(session_end),
                None if agent => i128::MAX,
                None => session_end,
            }),
        })
    }

    /// The live session a browser's token names.
    pub async fn session(&self, token: &str) -> Option<Session> {
        let mut inner = self.inner.lock().await;
        let key = hash(token);
        let session = inner.sessions.get(&key)?.clone();
        let live = !inner.revoked(&session.chain) && session.expires.is_none_or(|e| e > now_ms());
        if !live {
            inner.sessions.remove(&key);
            return None;
        }
        Some(session)
    }

    pub async fn end_session(&self, token: &str) {
        self.inner.lock().await.sessions.remove(&hash(token));
    }

    /// The session an agent's key (its seed, base58) acts as.
    pub async fn agent(&self, seed: &str) -> Option<Session> {
        let bytes: [u8; 32] = base58_decode(seed).ok()?.try_into().ok()?;
        let key_hash = hash(seed);
        {
            let mut inner = self.inner.lock().await;
            if let Some(s) = inner.sessions.get(&key_hash).cloned() {
                if !inner.revoked(&s.chain) && s.expires.is_none_or(|e| e > now_ms()) {
                    return Some(s);
                }
                inner.sessions.remove(&key_hash);
                return None;
            }
        }
        let signer = Ed25519Signer::import(&bytes).await.ok()?;
        let did = signer.did().to_string();
        let mut inner = self.inner.lock().await;
        let cid = inner.grants_to(Kind::Agent, &did).into_iter().next()?;
        let session = self.session_for(&mut inner, &cid, true).await.ok()?;
        inner.sessions.insert(key_hash, session.clone());
        Some(session)
    }

    /// Record an agent `caller` connected: `delegation` is from the
    /// caller's account to the agent's key, and `member` the agent's
    /// member id.
    pub async fn add_agent(
        &self,
        caller: &Session,
        delegation: &[u8],
        name: &str,
        member: &str,
    ) -> Result<(String, Level)> {
        ensure!(!caller.agent, "agents cannot connect agents");
        let d = parse(delegation)?;
        ensure!(
            d.issuer().as_str() == caller.account,
            "an agent must be delegated by your own account"
        );
        ensure!(
            d.expiration().is_some(),
            "an agent's access must have an expiry"
        );
        let mut inner = self.inner.lock().await;
        let parent = caller.chain[0].clone();
        let grant = Grant {
            label: Some(name.to_string()),
            ..Grant::under(Kind::Agent, member, &parent)
        };
        let (cid, level, _) = self.add(&mut inner, d, grant).await?;
        if level == Level::Admin {
            inner.state.grants.remove(&cid);
            self.save(&inner.state)?;
            bail!("an agent can have read or write access, not admin");
        }
        Ok((cid, level))
    }

    /// Record an invite: `delegation` is from the caller's device to the
    /// invite's key.
    pub async fn add_invite(
        &self,
        caller: &Session,
        delegation: &[u8],
        name: &str,
        attach: Option<String>,
    ) -> Result<(String, Level)> {
        ensure!(
            !caller.agent && caller.level == Level::Admin,
            "only admins invite people"
        );
        let d = parse(delegation)?;
        ensure!(
            d.issuer().as_str() == caller.principal,
            "an invite must be delegated by this device"
        );
        ensure!(
            matches!(d.subject(), Subject::Specific(s) if *s == self.did),
            "an invite must name this workspace"
        );
        ensure!(d.expiration().is_some(), "an invite must expire");
        let mut inner = self.inner.lock().await;
        let parent = caller.chain.last().cloned().expect("a session has a chain");
        let grant = Grant {
            invite: Some(InviteInfo {
                name: name.to_string(),
                attach,
                claimed: None,
            }),
            ..Grant::under(Kind::Invite, &caller.member, &parent)
        };
        let (cid, level, _) = self.add(&mut inner, d, grant).await?;
        Ok((cid, level))
    }

    /// Revoke the grant `cid`. Members revoke their own devices, agents
    /// and invites; admins revoke anything but the owner's membership.
    pub async fn revoke(&self, caller: &Session, cid: &str) -> Result<Kind> {
        let mut inner = self.inner.lock().await;
        let owner = inner.state.owner.clone();
        let grant = inner
            .state
            .grants
            .get(cid)
            .cloned()
            .ok_or_else(|| anyhow!("no such grant"))?;
        if grant.revoked.is_some() {
            return Ok(grant.kind);
        }
        let own = match grant.kind {
            Kind::Agent => inner
                .grant(grant.parent.as_deref().unwrap_or(""))
                .is_some_and(|p| p.member == caller.member),
            _ => grant.member == caller.member,
        };
        ensure!(!caller.agent, "agents cannot revoke access");
        ensure!(
            !(grant.kind == Kind::Member && owner.as_deref() == Some(grant.member.as_str())),
            "the workspace owner cannot be removed"
        );
        ensure!(
            caller.level == Level::Admin || (own && grant.kind != Kind::Member),
            "only admins revoke others' access"
        );
        inner.state.grants.get_mut(cid).expect("found").revoked = Some(Revocation {
            at: now_ms(),
            by: caller.member.clone(),
        });
        self.save(&inner.state)?;
        let dead: Vec<String> = inner
            .sessions
            .iter()
            .filter(|(_, s)| s.chain.iter().any(|c| c == cid))
            .map(|(k, _)| k.clone())
            .collect();
        for k in dead {
            inner.sessions.remove(&k);
        }
        Ok(grant.kind)
    }

    /// Revoke every membership `member` holds, and so every device and
    /// agent delegated under them; or, for an agent, its own grant. Admins
    /// remove anyone but the owner; a person removes their own agents.
    /// The removed agents' member ids.
    pub async fn remove_member(&self, caller: &Session, member: &str) -> Result<Vec<String>> {
        ensure!(!caller.agent, "agents cannot remove members");
        let (memberships, agents) = {
            let inner = self.inner.lock().await;
            ensure!(
                inner.state.owner.as_deref() != Some(member),
                "the workspace owner cannot be removed"
            );
            let memberships: Vec<String> = inner
                .state
                .grants
                .iter()
                .filter(|(_, g)| {
                    g.kind == Kind::Member && g.member == member && g.revoked.is_none()
                })
                .map(|(c, _)| c.clone())
                .collect();
            let agents: Vec<(String, String)> = inner
                .state
                .grants
                .iter()
                .filter(|(_, g)| {
                    g.kind == Kind::Agent
                        && g.parent.as_ref().is_some_and(|p| memberships.contains(p))
                })
                .map(|(c, g)| (c.clone(), g.member.clone()))
                .collect();
            let direct_agent: Vec<(String, String)> = inner
                .state
                .grants
                .iter()
                .filter(|(_, g)| g.kind == Kind::Agent && g.member == member && g.revoked.is_none())
                .map(|(c, g)| (c.clone(), g.member.clone()))
                .collect();
            (
                memberships,
                agents.into_iter().chain(direct_agent).collect::<Vec<_>>(),
            )
        };
        ensure!(
            !memberships.is_empty() || !agents.is_empty(),
            "no such member"
        );
        ensure!(
            memberships.is_empty() || caller.level == Level::Admin,
            "only admins remove members"
        );
        for cid in &memberships {
            self.revoke(caller, cid).await?;
        }
        for (cid, _) in &agents {
            self.revoke(caller, cid).await?;
        }
        Ok(agents.into_iter().map(|(_, m)| m).collect())
    }

    /// Store a passkey's wrapping of an account secret under its custody
    /// key. `custody_signature` proves the caller holds that key; the
    /// account's own signature proves the secret is a member's.
    pub async fn put_custody(
        &self,
        custody: &str,
        envelope: &str,
        nonce: &str,
        custody_signature: &str,
    ) -> Result<()> {
        let mut inner = self.inner.lock().await;
        Self::spend(&mut inner, nonce)?;
        verify_signed(
            custody,
            custody_signature,
            CUSTODY_CONTEXT,
            &[self.did.as_str(), nonce, "store"],
        )?;
        let bytes = decode(envelope)?;
        ensure!(bytes.len() < 256, "an envelope is short");
        inner.state.custody.insert(
            custody.to_string(),
            Custody {
                envelope: envelope.to_string(),
                created: now_ms(),
            },
        );
        self.save(&inner.state)
    }

    /// The wrapped secret a custody key stored, for the holder of that
    /// key.
    pub async fn unlock(&self, custody: &str, nonce: &str, signature: &str) -> Result<String> {
        let mut inner = self.inner.lock().await;
        Self::spend(&mut inner, nonce)?;
        verify_signed(
            custody,
            signature,
            CUSTODY_CONTEXT,
            &[self.did.as_str(), nonce, "unlock"],
        )?;
        inner
            .state
            .custody
            .get(custody)
            .map(|c| c.envelope.clone())
            .ok_or_else(|| anyhow!("this passkey is not registered with this workspace"))
    }

    /// Every grant, for the members page: who holds what, under whom,
    /// and what was revoked.
    pub async fn roster(&self) -> serde_json::Value {
        let mut inner = self.inner.lock().await;
        let owner = inner.state.owner.clone();
        let grants: Vec<(String, Grant)> = inner
            .state
            .grants
            .iter()
            .map(|(c, g)| (c.clone(), g.clone()))
            .collect();
        let mut out = Vec::new();
        for (cid, g) in grants {
            let Ok(d) = inner.delegation(&cid) else {
                continue;
            };
            let parent_member = g
                .parent
                .as_deref()
                .and_then(|p| inner.grant(p))
                .map(|p| p.member.clone());
            out.push(serde_json::json!({
                "cid": cid,
                "kind": g.kind,
                "member": g.member,
                "parent": g.parent,
                "parent_member": parent_member,
                "issuer": d.issuer().to_string(),
                "audience": d.audience().to_string(),
                "command": d.command().to_string(),
                "level": Level::of(d.command()).map(Level::as_str),
                "expires": d.expiration().map(|t| t.to_unix() as i128 * 1000),
                "issued": g.issued,
                "label": g.label,
                "invite": g.invite,
                "revoked": g.revoked,
            }));
        }
        serde_json::json!({
            "workspace": self.did.to_string(),
            "owner": owner,
            "grants": out,
        })
    }

    /// The live level of each member with a membership.
    pub async fn levels(&self) -> HashMap<String, Level> {
        let mut inner = self.inner.lock().await;
        let mut out: HashMap<String, Level> = HashMap::new();
        let cids: Vec<(String, String)> = inner
            .state
            .grants
            .iter()
            .filter(|(_, g)| matches!(g.kind, Kind::Member | Kind::Agent) && g.revoked.is_none())
            .map(|(c, g)| (c.clone(), g.member.clone()))
            .collect();
        for (cid, member) in cids {
            let Ok(chain) = inner.chain(&cid) else {
                continue;
            };
            if let Ok((level, _)) = self.verify(&mut inner, &chain, None).await {
                let entry = out.entry(member).or_insert(level);
                *entry = (*entry).max(level);
            }
        }
        out
    }
}

/// Write `bytes` to `path` readable only by this user, atomically.
pub fn write_private(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Signer as _;

    /// A key as the browser holds one: its seed signs challenges, and as
    /// a dialog signer it signs delegations.
    struct Key {
        seed: [u8; 32],
        signer: Signer,
    }

    impl Key {
        async fn new() -> Self {
            Self::from_seed(rand::random()).await
        }

        async fn from_seed(seed: [u8; 32]) -> Self {
            Self {
                seed,
                signer: Signer::from(Ed25519Signer::import(&seed).await.unwrap()),
            }
        }

        fn did(&self) -> String {
            self.signer.did().to_string()
        }

        fn sign(&self, context: &str, fields: &[&str]) -> String {
            let mut message = context.to_string();
            for f in fields {
                message.push('\n');
                message.push_str(f);
            }
            let key = ed25519_dalek::SigningKey::from_bytes(&self.seed);
            encode(&key.sign(message.as_bytes()).to_bytes())
        }

        async fn delegate(
            &self,
            to: &str,
            subject: Option<&str>,
            level: Level,
            expires_in_secs: Option<u64>,
        ) -> Vec<u8> {
            let subject = match subject {
                Some(s) => Subject::Specific(s.parse().unwrap()),
                None => Subject::Any,
            };
            let builder = DelegationBuilder::new()
                .issuer(self.signer.clone())
                .audience(&to.parse::<Did>().unwrap())
                .subject(subject)
                .command(level.command());
            let d: Dlg = match expires_in_secs {
                Some(secs) => {
                    builder
                        .expiration(
                            Timestamp::new(
                                std::time::SystemTime::now() + std::time::Duration::from_secs(secs),
                            )
                            .unwrap(),
                        )
                        .try_build()
                        .await
                }
                None => builder.try_build().await,
            }
            .unwrap();
            d.encoded().to_vec()
        }
    }

    async fn access() -> (Access, String) {
        let dir = std::env::temp_dir().join(format!("nd-access-{}", crate::model::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.to_str().unwrap().to_string();
        (Access::open(&dir).await.unwrap(), dir)
    }

    /// Claim an invite whose link secret is `code` as a new account.
    async fn claim(access: &Access, code: &str, member: &str) -> Key {
        let invite = Key::from_seed(hkdf(code.as_bytes(), INVITE_CONTEXT)).await;
        let account = Key::new().await;
        let ws = access.workspace();
        let claim = invite
            .delegate(&account.did(), Some(&ws), Level::Admin, None)
            .await;
        let plan = access.plan_claim(&invite.did(), &claim).await.unwrap();
        access.complete_claim(&plan, member).await.unwrap();
        account
    }

    /// Sign a new device in for `account`.
    async fn device(access: &Access, account: &Key) -> (Key, String, Session) {
        let device = Key::new().await;
        let delegation = account
            .delegate(&device.did(), None, Level::Admin, None)
            .await;
        let nonce = access.challenge().await;
        let ws = access.workspace();
        let sig = device.sign(SESSION_CONTEXT, &[&ws, &nonce]);
        let (token, session) = access
            .sign_in(
                &device.did(),
                Some(&encode(&delegation)),
                Some("test".into()),
                &nonce,
                &sig,
            )
            .await
            .unwrap();
        (device, token, session)
    }

    /// An invite from `session`'s device; its link secret.
    async fn invite(access: &Access, device: &Key, session: &Session, level: Level) -> String {
        let code = secret_token();
        let key = Key::from_seed(hkdf(code.as_bytes(), INVITE_CONTEXT)).await;
        let ws = access.workspace();
        let d = device
            .delegate(&key.did(), Some(&ws), level, Some(7 * 86400))
            .await;
        access.add_invite(session, &d, "Guest", None).await.unwrap();
        code
    }

    #[tokio::test]
    async fn it_lets_the_bootstrap_link_claim_the_workspace_once() {
        let (access, _) = access().await;
        access.bootstrap("first-code").await.unwrap();
        let owner = claim(&access, "first-code", "m-owner").await;
        assert_eq!(access.owner().await.as_deref(), Some("m-owner"));
        let (_, _, session) = device(&access, &owner).await;
        assert_eq!(session.level, Level::Admin);
        assert_eq!(session.member, "m-owner");

        // The link is spent: a second account cannot claim with it.
        let invite = Key::from_seed(hkdf(b"first-code", INVITE_CONTEXT)).await;
        let other = Key::new().await;
        let d = invite
            .delegate(&other.did(), Some(&access.workspace()), Level::Admin, None)
            .await;
        assert!(access.plan_claim(&invite.did(), &d).await.is_err());
        // And bootstrapping again once owned does nothing.
        access.bootstrap("second-code").await.unwrap();
        let invite = Key::from_seed(hkdf(b"second-code", INVITE_CONTEXT)).await;
        let d = invite
            .delegate(&other.did(), Some(&access.workspace()), Level::Admin, None)
            .await;
        assert!(access.plan_claim(&invite.did(), &d).await.is_err());
    }

    #[tokio::test]
    async fn it_admits_an_invited_account_at_the_invites_level_once() {
        let (access, _) = access().await;
        access.bootstrap("code").await.unwrap();
        let owner = claim(&access, "code", "m-owner").await;
        let (owner_device, _, owner_session) = device(&access, &owner).await;

        let code = invite(&access, &owner_device, &owner_session, Level::Write).await;
        let guest = claim(&access, &code, "m-guest").await;
        let (_, token, session) = device(&access, &guest).await;
        assert_eq!(session.level, Level::Write);
        assert_eq!(session.member, "m-guest");
        assert!(access.session(&token).await.is_some());

        // Asking for more than the invite gave still yields its level.
        let invite_key = Key::from_seed(hkdf(code.as_bytes(), INVITE_CONTEXT)).await;
        let again = Key::new().await;
        let d = invite_key
            .delegate(&again.did(), Some(&access.workspace()), Level::Admin, None)
            .await;
        assert!(
            access.plan_claim(&invite_key.did(), &d).await.is_err(),
            "an invite is spent once claimed"
        );
    }

    #[tokio::test]
    async fn it_refuses_invites_from_non_admins_and_claims_signed_by_another_key() {
        let (access, _) = access().await;
        access.bootstrap("code").await.unwrap();
        let owner = claim(&access, "code", "m-owner").await;
        let (owner_device, _, owner_session) = device(&access, &owner).await;
        let code = invite(&access, &owner_device, &owner_session, Level::Write).await;
        let writer = claim(&access, &code, "m-writer").await;
        let (writer_device, _, writer_session) = device(&access, &writer).await;

        let key = Key::new().await;
        let d = writer_device
            .delegate(
                &key.did(),
                Some(&access.workspace()),
                Level::Write,
                Some(3600),
            )
            .await;
        assert!(
            access
                .add_invite(&writer_session, &d, "x", None)
                .await
                .is_err()
        );

        // A claim must be signed by the invite's own key.
        let code = invite(&access, &owner_device, &owner_session, Level::Read).await;
        let invite_key = Key::from_seed(hkdf(code.as_bytes(), INVITE_CONTEXT)).await;
        let impostor = Key::new().await;
        let target = Key::new().await;
        let d = impostor
            .delegate(&target.did(), Some(&access.workspace()), Level::Read, None)
            .await;
        assert!(access.plan_claim(&invite_key.did(), &d).await.is_err());
    }

    #[tokio::test]
    async fn it_refuses_a_device_delegated_by_an_account_that_is_not_a_member() {
        let (access, _) = access().await;
        let stranger = Key::new().await;
        let device_key = Key::new().await;
        let delegation = stranger
            .delegate(&device_key.did(), None, Level::Admin, None)
            .await;
        let nonce = access.challenge().await;
        let sig = device_key.sign(SESSION_CONTEXT, &[&access.workspace(), &nonce]);
        assert!(
            access
                .sign_in(
                    &device_key.did(),
                    Some(&encode(&delegation)),
                    None,
                    &nonce,
                    &sig
                )
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn it_needs_the_devices_signature_over_a_fresh_challenge() {
        let (access, _) = access().await;
        access.bootstrap("code").await.unwrap();
        let owner = claim(&access, "code", "m-owner").await;
        let (device_key, _, _) = device(&access, &owner).await;
        let ws = access.workspace();

        let nonce = access.challenge().await;
        let other = Key::new().await;
        let forged = other.sign(SESSION_CONTEXT, &[&ws, &nonce]);
        assert!(
            access
                .sign_in(&device_key.did(), None, None, &nonce, &forged)
                .await
                .is_err()
        );

        let nonce = access.challenge().await;
        let sig = device_key.sign(SESSION_CONTEXT, &[&ws, &nonce]);
        assert!(
            access
                .sign_in(&device_key.did(), None, None, &nonce, &sig)
                .await
                .is_ok()
        );
        assert!(
            access
                .sign_in(&device_key.did(), None, None, &nonce, &sig)
                .await
                .is_err(),
            "a challenge is answered once"
        );
    }

    #[tokio::test]
    async fn it_ends_a_devices_sessions_when_the_device_is_revoked() {
        let (access, _) = access().await;
        access.bootstrap("code").await.unwrap();
        let owner = claim(&access, "code", "m-owner").await;
        let (device_key, token, session) = device(&access, &owner).await;
        let device_cid = session.chain.last().unwrap().clone();
        let (_, _, other_session) = device(&access, &owner).await;

        access.revoke(&other_session, &device_cid).await.unwrap();
        assert!(access.session(&token).await.is_none());
        let nonce = access.challenge().await;
        let sig = device_key.sign(SESSION_CONTEXT, &[&access.workspace(), &nonce]);
        assert!(
            access
                .sign_in(&device_key.did(), None, None, &nonce, &sig)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn it_cuts_off_a_removed_member_and_the_agents_they_connected() {
        let (access, _) = access().await;
        access.bootstrap("code").await.unwrap();
        let owner = claim(&access, "code", "m-owner").await;
        let (owner_device, _, owner_session) = device(&access, &owner).await;
        let code = invite(&access, &owner_device, &owner_session, Level::Write).await;
        let guest = claim(&access, &code, "m-guest").await;
        let (_, token, guest_session) = device(&access, &guest).await;

        let agent = Key::new().await;
        let d = guest
            .delegate(
                &agent.did(),
                Some(&access.workspace()),
                Level::Write,
                Some(86400),
            )
            .await;
        access
            .add_agent(&guest_session, &d, "Helper", "m-agent")
            .await
            .unwrap();
        let seed = bs58(&agent.seed);
        let agent_session = access.agent(&seed).await.unwrap();
        assert_eq!(agent_session.member, "m-agent");
        assert_eq!(agent_session.level, Level::Write);

        // The guest cannot remove the owner.
        assert!(
            access
                .remove_member(&guest_session, "m-owner")
                .await
                .is_err()
        );
        let agents = access
            .remove_member(&owner_session, "m-guest")
            .await
            .unwrap();
        assert_eq!(agents, vec!["m-agent".to_string()]);
        assert!(access.session(&token).await.is_none());
        assert!(access.agent(&seed).await.is_none());
        assert!(access.account(&guest.did()).await.is_none());
    }

    #[tokio::test]
    async fn it_holds_agents_to_an_expiry_below_admin_and_to_their_owners_account() {
        let (access, _) = access().await;
        access.bootstrap("code").await.unwrap();
        let owner = claim(&access, "code", "m-owner").await;
        let (_, _, session) = device(&access, &owner).await;
        let ws = access.workspace();
        let agent = Key::new().await;

        let no_expiry = owner
            .delegate(&agent.did(), Some(&ws), Level::Write, None)
            .await;
        assert!(
            access
                .add_agent(&session, &no_expiry, "a", "m-a")
                .await
                .is_err()
        );
        let admin = owner
            .delegate(&agent.did(), Some(&ws), Level::Admin, Some(3600))
            .await;
        assert!(
            access
                .add_agent(&session, &admin, "a", "m-a")
                .await
                .is_err()
        );
        assert!(access.agent(&bs58(&agent.seed)).await.is_none());
        let other_account = Key::new().await;
        let foreign = other_account
            .delegate(&agent.did(), Some(&ws), Level::Read, Some(3600))
            .await;
        assert!(
            access
                .add_agent(&session, &foreign, "a", "m-a")
                .await
                .is_err()
        );

        let read = owner
            .delegate(&agent.did(), Some(&ws), Level::Read, Some(3600))
            .await;
        let (cid, level) = access.add_agent(&session, &read, "a", "m-a").await.unwrap();
        assert_eq!(level, Level::Read);
        assert_eq!(
            access.agent(&bs58(&agent.seed)).await.unwrap().level,
            Level::Read
        );
        access.revoke(&session, &cid).await.unwrap();
        assert!(access.agent(&bs58(&agent.seed)).await.is_none());
    }

    #[tokio::test]
    async fn it_keeps_grants_across_a_restart_but_not_sessions() {
        let (access, dir) = access().await;
        access.bootstrap("code").await.unwrap();
        let owner = claim(&access, "code", "m-owner").await;
        let (device_key, token, _) = device(&access, &owner).await;
        drop(access);

        let access = Access::open(&dir).await.unwrap();
        assert_eq!(access.owner().await.as_deref(), Some("m-owner"));
        assert!(access.session(&token).await.is_none());
        let nonce = access.challenge().await;
        let sig = device_key.sign(SESSION_CONTEXT, &[&access.workspace(), &nonce]);
        let (_, session) = access
            .sign_in(&device_key.did(), None, None, &nonce, &sig)
            .await
            .unwrap();
        assert_eq!(session.level, Level::Admin);
    }

    #[tokio::test]
    async fn it_keeps_a_bounded_number_of_challenges() {
        let (access, _) = access().await;
        for _ in 0..=MAX_CHALLENGES {
            access.challenge().await;
        }
        assert!(access.inner.lock().await.challenges.len() <= MAX_CHALLENGES);
    }

    #[tokio::test]
    async fn it_returns_a_wrapped_secret_only_to_its_custody_key() {
        let (access, _) = access().await;
        let custody = Key::new().await;
        let ws = access.workspace();
        let nonce = access.challenge().await;
        let sig = custody.sign(CUSTODY_CONTEXT, &[&ws, &nonce, "store"]);
        access
            .put_custody(&custody.did(), "c2VhbGVk", &nonce, &sig)
            .await
            .unwrap();

        let nonce = access.challenge().await;
        let other = Key::new().await;
        let bad = other.sign(CUSTODY_CONTEXT, &[&ws, &nonce, "unlock"]);
        assert!(access.unlock(&custody.did(), &nonce, &bad).await.is_err());
        let nonce = access.challenge().await;
        // A store signature cannot be replayed as an unlock.
        let store = custody.sign(CUSTODY_CONTEXT, &[&ws, &nonce, "store"]);
        assert!(access.unlock(&custody.did(), &nonce, &store).await.is_err());
        let nonce = access.challenge().await;
        let ok = custody.sign(CUSTODY_CONTEXT, &[&ws, &nonce, "unlock"]);
        assert_eq!(
            access.unlock(&custody.did(), &nonce, &ok).await.unwrap(),
            "c2VhbGVk"
        );
    }

    /// Bytes `web/js/ucan.js` produced for seeds of 7s (issuer) and 8s
    /// (audience), command `/use/get`, expiry 2000000000 and a nonce of
    /// 1s. dialog-ucan-core must read and verify them as its own.
    const BROWSER_DELEGATION: &str = "825840c6b2b0f24660b2a4bf5081a004a316f62e23042178746f43909ee36065177cd353553f412050107f062c41aaa2e4bc15eff54710fb0941231ea2730017660304a26168483401ed01ed011371737563616e2f646c6740312e302e302d72632e31a76361756478386469643a6b65793a7a364d6b666d6d353766736236564c377a56757350387a65413953596b434b647655686279324737596838767651315063636d64682f7573652f676574636578701a773594006369737378386469643a6b65793a7a364d6b76447147543534635865735947764142704631556170564e776a43715263616669345078365468763554335a63706f6c806373756278386469643a6b65793a7a364d6b76447147543534635865735947764142704631556170564e776a43715263616669345078365468763554335a656e6f6e63655001010101010101010101010101010101";

    #[tokio::test]
    async fn it_verifies_a_delegation_the_browser_signed() {
        let bytes: Vec<u8> = (0..BROWSER_DELEGATION.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&BROWSER_DELEGATION[i..i + 2], 16).unwrap())
            .collect();
        let d = parse(&bytes).unwrap();
        let issuer = Key::from_seed([7; 32]).await;
        let audience = Key::from_seed([8; 32]).await;
        assert_eq!(d.issuer().to_string(), issuer.did());
        assert_eq!(d.audience().to_string(), audience.did());
        assert_eq!(Level::of(d.command()), Some(Level::Read));
        d.verify_signature(&dialog_credentials::DidKeyResolver)
            .await
            .unwrap();
        assert_eq!(
            d.encoded(),
            bytes.as_slice(),
            "the browser's encoding is canonical"
        );
    }

    fn bs58(bytes: &[u8]) -> String {
        const ALPHABET: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
        let mut digits: Vec<u8> = Vec::new();
        for &byte in bytes {
            let mut carry = byte as u32;
            for d in digits.iter_mut() {
                carry += (*d as u32) << 8;
                *d = (carry % 58) as u8;
                carry /= 58;
            }
            while carry > 0 {
                digits.push((carry % 58) as u8);
                carry /= 58;
            }
        }
        let zeros = bytes.iter().take_while(|&&b| b == 0).count();
        std::iter::repeat_n('1', zeros)
            .chain(digits.iter().rev().map(|&d| ALPHABET[d as usize] as char))
            .collect()
    }
}
