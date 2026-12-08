//! The only storage: one dialog repository on disk, its `main` branch.
//!
//! Reads go straight to dialog on every call; nothing is cached here.
//! Writes are serialized through one lock so two commands never race for
//! the branch head.
//!
//! Each member writes through its own session of the server's peer, a key
//! derived from the member's id, so the revisions it makes name it as their
//! issuer. Writes outside any member (seeding) use the server's session.

use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context, Result};
use dialog_capability::Subject;
use dialog_corpus::{Changes, Entity, Fact, Instruction, Pick, Relation, Selector, Value};
use dialog_credentials::{Ed25519Signer, SignerCredential};
use dialog_effects::storage::{Directory, Location};
use dialog_peer::{Peer, Session};
use dialog_repository::{Branch, RepositoryExt as _};
use dialog_storage::provider::storage::{NativeSpace, Storage};
use futures_util::TryStreamExt as _;
use tokio::sync::Mutex;

/// Every attribute this app writes lives under this prefix.
pub const PREFIX: &str = "notion.";

/// The attributes of one entity, keyed by relation name. Each is
/// cardinality-one: the app always writes under `Pick::Last`.
pub type Attrs = BTreeMap<String, Value>;

tokio::task_local! {
    /// The member whose request is running: its writes are made with that
    /// member's session.
    pub static AUTHOR: String;
}

type MemberSession = Arc<Peer<NativeSpace, Session>>;

#[derive(Clone)]
pub struct Store {
    peer: Arc<Peer<NativeSpace>>,
    session: MemberSession,
    members: Arc<Mutex<HashMap<String, MemberSession>>>,
    branch: Arc<Branch>,
    write: Arc<Mutex<()>>,
}

/// One change to make in a commit.
#[derive(Debug, Clone)]
pub enum Change {
    /// Set `entity.attribute` to `value`, replacing what was there.
    Set(Entity, String, Value),
    /// Remove `entity.attribute` entirely.
    Unset(Entity, String),
}

pub fn entity(id: &str) -> Result<Entity> {
    Entity::from_str(&format!("urn:notion:{id}")).context("invalid id")
}

pub fn id_of(entity: &Entity) -> String {
    let text = entity.to_string();
    text.strip_prefix("urn:notion:")
        .unwrap_or(&text)
        .to_string()
}

pub fn relation(name: &str) -> Result<Relation> {
    Relation::from_str(name).with_context(|| format!("invalid attribute {name}"))
}

impl Store {
    pub async fn open(dir: &str) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let dir = std::fs::canonicalize(dir)?.to_string_lossy().to_string();
        let key_path = format!("{dir}/peer.key");
        let seed: [u8; 32] = match std::fs::read(&key_path) {
            Ok(bytes) => bytes
                .try_into()
                .map_err(|_| anyhow::anyhow!("{key_path} is not a 32-byte key"))?,
            Err(_) => {
                let seed: [u8; 32] = rand::random();
                std::fs::write(&key_path, seed)?;
                seed
            }
        };
        let credential = SignerCredential::from(Ed25519Signer::import(&seed).await?);
        let storage = dialog_peer::helpers::test_owned(Storage::<NativeSpace>::default()).await;
        let peer = dialog_peer::helpers::open_peer_as(
            storage,
            Location::new(Directory::At(dir.clone()), "profile"),
            credential,
        )
        .await?;
        let session = peer
            .session(b"notion-dialog")
            .space(peer.state())
            .allow(Subject::any())
            .await?;
        let repo = peer.space("workspace").open().perform(&session).await?;
        let branch = repo.branch("main").open().perform(&session).await?;
        Ok(Self {
            peer: Arc::new(peer),
            session: Arc::new(session),
            members: Default::default(),
            branch: Arc::new(branch),
            write: Arc::new(Mutex::new(())),
        })
    }

    /// The session `member` writes with. Its key is derived from the
    /// server's key and the member id, so it is the same on every start.
    pub async fn member_session(&self, member: &str) -> Result<MemberSession> {
        let mut members = self.members.lock().await;
        if let Some(session) = members.get(member) {
            return Ok(session.clone());
        }
        let session = Arc::new(
            self.peer
                .session(format!("member:{member}"))
                .space(self.peer.state())
                .allow(Subject::any())
                .await?,
        );
        members.insert(member.to_string(), session.clone());
        Ok(session)
    }

    /// The DID of the key `member` writes with: the issuer history records
    /// for its revisions.
    pub async fn member_key(&self, member: &str) -> Result<String> {
        Ok(self.member_session(member).await?.did().to_string())
    }

    /// The session for the running request's author, or the server's own.
    async fn writer(&self) -> Result<MemberSession> {
        match AUTHOR.try_with(Clone::clone) {
            Ok(member) if !member.is_empty() => self.member_session(&member).await,
            _ => Ok(self.session.clone()),
        }
    }

    /// The DID that issued the revision `version` names, if it is known.
    pub async fn issuer(
        &self,
        version: &dialog_corpus::history::Version,
    ) -> Result<Option<String>> {
        use dialog_corpus::history::History as _;
        let history = self.branch.history(self.session.as_ref());
        Ok(history
            .revision_record(version)
            .await?
            .map(|record| record.issuer))
    }

    async fn select(
        &self,
        selector: Selector<dialog_corpus::selector::Constrained>,
    ) -> Result<Vec<Fact>> {
        let rows: Vec<Fact> = self
            .branch
            .claims()
            .select(selector)
            .to_owned()
            .perform(self.session.as_ref())
            .await?
            .try_collect()
            .await?;
        Ok(rows)
    }

    /// Every attribute of `id` this app knows about.
    pub async fn attrs(&self, id: &str) -> Result<Attrs> {
        let facts = self.select(Selector::new().of(entity(id)?)).await?;
        Ok(facts
            .into_iter()
            .filter(|fact| fact.the.as_str().starts_with(PREFIX))
            .map(|fact| (fact.the.to_string(), fact.is))
            .collect())
    }

    /// The ids whose `attribute` points at `target`.
    pub async fn referrers(&self, attribute: &str, target: &str) -> Result<Vec<String>> {
        let facts = self
            .select(
                Selector::new()
                    .the(relation(attribute)?)
                    .is(Value::Entity(entity(target)?)),
            )
            .await?;
        Ok(facts.iter().map(|fact| id_of(&fact.of)).collect())
    }

    /// Every `(id, value)` of `attribute`.
    pub async fn scan(&self, attribute: &str) -> Result<Vec<(String, Value)>> {
        let facts = self
            .select(Selector::new().the(relation(attribute)?))
            .await?;
        Ok(facts
            .into_iter()
            .map(|fact| (id_of(&fact.of), fact.is))
            .collect())
    }

    /// The ids holding `attribute == value`.
    pub async fn having(&self, attribute: &str, value: Value) -> Result<Vec<String>> {
        let facts = self
            .select(Selector::new().the(relation(attribute)?).is(value))
            .await?;
        Ok(facts.iter().map(|fact| id_of(&fact.of)).collect())
    }

    /// Read the durable claim history for the blocks in this workspace,
    /// including drafting table shapes, in commit order: by causal depth,
    /// each revision's records together. The tree is not in that order once
    /// several members write, since their origins interleave.
    pub async fn block_history(
        &self,
    ) -> Result<
        Vec<(
            dialog_corpus::history::Version,
            dialog_corpus::history::Record,
        )>,
    > {
        use dialog_corpus::history::HistorySelector;
        let history = self.branch.history(self.session.as_ref());
        let mut records: Vec<_> = history
            .select(HistorySelector::All)
            .try_filter(|(_, record)| {
                let the = record.claim().the.as_str();
                std::future::ready(
                    the.starts_with("notion.block/")
                        || the.starts_with("notion.shape/")
                        || the.starts_with("notion.board/"),
                )
            })
            .try_collect()
            .await?;
        records.sort_by_key(|(version, _)| version.key_bytes());
        Ok(records)
    }

    /// Apply `changes` as one dialog commit.
    pub async fn commit(&self, changes: Vec<Change>) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        // The last change to a cell wins.
        let mut seen = std::collections::HashSet::new();
        let mut deduped = Vec::with_capacity(changes.len());
        for change in changes.into_iter().rev() {
            let key = match &change {
                Change::Set(e, a, _) | Change::Unset(e, a) => format!("{e} {a}"),
            };
            if seen.insert(key) {
                deduped.push(change);
            }
        }
        deduped.reverse();
        let changes = deduped;
        let _guard = self.write.lock().await;
        let mut instructions = Vec::with_capacity(changes.len());
        for change in changes {
            match change {
                Change::Set(of, the, is) => instructions.push(Instruction::Assert(
                    Fact {
                        the: relation(&the)?,
                        of,
                        is,
                        cause: None,
                    },
                    Pick::Last,
                )),
                Change::Unset(of, the) => {
                    let current = self
                        .select(Selector::new().the(relation(&the)?).of(of.clone()))
                        .await?;
                    for fact in current {
                        instructions.push(Instruction::Retract(fact));
                    }
                }
            }
        }
        if instructions.is_empty() {
            return Ok(());
        }
        let changes: Changes = instructions.into_iter().collect();
        let writer = self.writer().await?;
        // One process owns the repository and serializes its writes under
        // `self.write`, so the head cannot move between pin and publish.
        #[allow(deprecated)]
        self.branch
            .transaction()
            .integrate(changes)
            .commit()
            .publish()
            .perform(writer.as_ref())
            .await?;
        Ok(())
    }
}
