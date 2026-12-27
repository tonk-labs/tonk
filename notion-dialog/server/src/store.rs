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
use dialog_corpus::{Changes, Entity, Fact, Instruction, Cardinality, Relation, Selector, Value};
use dialog_credentials::{Ed25519Signer, SignerCredential};
use dialog_effects::storage::{Directory, Location};
use dialog_peer::{Peer, Session};
use dialog_repository::{Branch, RepositoryExt as _, spaces};
use dialog_storage::provider::storage::{NativeSpace, Storage};
use futures_util::TryStreamExt as _;
use tokio::sync::Mutex;

/// Every attribute this app writes lives under this prefix.
pub const PREFIX: &str = "notion.";

/// The attributes of one entity, keyed by relation name. Each is
/// cardinality-one: the app always writes under `Cardinality::One`.
pub type Attrs = BTreeMap<String, Value>;

tokio::task_local! {
    /// The member whose request is running: its writes are made with that
    /// member's session.
    pub static AUTHOR: String;
}

type MemberSession = Arc<Peer<NativeSpace, Session>>;

/// One history record with the revision that made it.
pub type HistoryEntry = (
    dialog_corpus::history::Version,
    dialog_corpus::history::Record,
);

/// The workspace's block history as of one head revision.
struct HistoryCache {
    head: dialog_corpus::history::Version,
    records: Arc<Vec<HistoryEntry>>,
}

/// How far back to walk from a new head to the cached one before reading
/// the whole history again instead.
const HISTORY_CATCH_UP: usize = 256;

#[derive(Clone)]
pub struct Store {
    peer: Arc<Peer<NativeSpace>>,
    session: MemberSession,
    members: Arc<Mutex<HashMap<String, MemberSession>>>,
    branch: Arc<Branch>,
    write: Arc<Mutex<()>>,
    history: Arc<Mutex<Option<HistoryCache>>>,
    links: Arc<Mutex<Option<HashMap<String, String>>>>,
    pub text_mode: crate::text::Mode,
    docs: Arc<Mutex<crate::text::Docs>>,
}

/// What a block's text holds when it links to a page.
const PAGE_LINK: &str = "(page:";

/// One change to make in a commit.
#[derive(Debug, Clone)]
pub enum Change {
    /// Set `entity.attribute` to `value`, replacing what was there.
    Set(Entity, String, Value),
    /// Remove `entity.attribute` entirely.
    Unset(Entity, String),
}

/// A save merged into its block's document.
pub struct Merged {
    /// The block's text once merged.
    pub text: String,
    /// The heads of the writer's own line: the version their save is.
    pub own: String,
    /// The heads of the merged document: the version `text` is.
    pub heads: String,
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

/// The peer records where its workspace is as an absolute path, so a data
/// directory copied or restored somewhere else would go on writing to the
/// old place. Point the record at the workspace beside the profile.
async fn follow_workspace(peer: &Peer<NativeSpace>, dir: &str) -> Result<()> {
    if !std::path::Path::new(dir).join("workspace").is_dir() {
        return Ok(());
    }
    let here = Location::new(Directory::At(dir.to_string()), "workspace");
    let state = peer.state();
    state.refresh(peer).await?;
    for (subject, location) in spaces::find(state, &peer.did(), "workspace", peer).await? {
        if location.uri() != here.uri() {
            spaces::record(state, &peer.did(), &subject, "workspace", &here, peer).await?;
        }
    }
    Ok(())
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
        follow_workspace(&peer, &dir).await?;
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
            history: Default::default(),
            links: Default::default(),
            text_mode: crate::text::Mode::from_env(),
            docs: Default::default(),
        })
    }

    /// The same store keeping block text as `mode` says.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_text_mode(mut self, mode: crate::text::Mode) -> Self {
        self.text_mode = mode;
        self
    }

    /// Hold off every write while the guard lives: the repository on disk
    /// stays as one commit left it.
    pub async fn hold_writes(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.write.lock().await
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
    /// including board items, in commit order: by causal depth,
    /// each revision's records together. The tree is not in that order once
    /// several members write, since their origins interleave.
    ///
    /// Reading the whole history takes seconds on a big workspace, so the
    /// result is kept, and when the head has moved only the revisions made
    /// since are read and added.
    pub async fn block_history(&self) -> Result<Arc<Vec<HistoryEntry>>> {
        use dialog_corpus::history::HistorySelector;
        let Some(head) = self.branch.revision().map(|r| r.version()) else {
            return Ok(Arc::new(Vec::new()));
        };
        let mut cache = self.history.lock().await;
        if let Some(cached) = cache.as_ref() {
            if cached.head == head {
                return Ok(cached.records.clone());
            }
            if let Some(new) = self.revisions_since(head, cached.head).await? {
                let cached = cache.take().expect("checked above");
                // Copied only when a reader still holds the old list.
                let mut records =
                    Arc::try_unwrap(cached.records).unwrap_or_else(|shared| (*shared).clone());
                for version in new {
                    let added: Vec<_> = self
                        .branch
                        .history(self.session.as_ref())
                        .select(HistorySelector::At(version))
                        .try_filter(|(_, record)| std::future::ready(is_block_record(record)))
                        .try_collect()
                        .await?;
                    records.extend(added);
                }
                records.sort_by_key(|(version, _)| version.key_bytes());
                let records = Arc::new(records);
                *cache = Some(HistoryCache {
                    head,
                    records: records.clone(),
                });
                return Ok(records);
            }
        }
        let mut records: Vec<_> = self
            .branch
            .history(self.session.as_ref())
            .select(HistorySelector::All)
            .try_filter(|(_, record)| std::future::ready(is_block_record(record)))
            .try_collect()
            .await?;
        records.sort_by_key(|(version, _)| version.key_bytes());
        let records = Arc::new(records);
        *cache = Some(HistoryCache {
            head,
            records: records.clone(),
        });
        Ok(records)
    }

    /// The revisions between `known` (exclusive) and `head` (inclusive), by
    /// following parents back from `head`; None when `known` is not reached
    /// within a few hundred revisions.
    async fn revisions_since(
        &self,
        head: dialog_corpus::history::Version,
        known: dialog_corpus::history::Version,
    ) -> Result<Option<Vec<dialog_corpus::history::Version>>> {
        use dialog_corpus::history::History as _;
        let history = self.branch.history(self.session.as_ref());
        let mut found = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut pending = vec![head];
        let mut reached = false;
        while let Some(version) = pending.pop() {
            if version == known {
                reached = true;
                continue;
            }
            if !seen.insert(version) {
                continue;
            }
            if found.len() >= HISTORY_CATCH_UP {
                return Ok(None);
            }
            let Some(record) = history.revision_record(&version).await? else {
                return Ok(None);
            };
            found.push(version);
            pending.extend(record.parents.iter().copied());
        }
        Ok(reached.then_some(found))
    }

    /// Apply `changes` as one dialog commit.
    /// The blocks whose text links to a page, with their text. Read from
    /// the workspace once, then kept current by `commit`.
    pub async fn page_links(&self) -> Result<Vec<(String, String)>> {
        let mut links = self.links.lock().await;
        if links.is_none() {
            let mut found = HashMap::new();
            for (id, value) in self.scan(crate::schema::TEXT).await? {
                if let Value::String(text) = value
                    && text.contains(PAGE_LINK)
                {
                    found.insert(id, text);
                }
            }
            *links = Some(found);
        }
        let links = links.as_ref().expect("filled above");
        Ok(links
            .iter()
            .map(|(id, text)| (id.clone(), text.clone()))
            .collect())
    }

    async fn note_links(&self, changes: &[Change]) {
        let mut links = self.links.lock().await;
        let Some(links) = links.as_mut() else { return };
        for change in changes {
            match change {
                Change::Set(e, the, Value::String(text))
                    if the == crate::schema::TEXT && text.contains(PAGE_LINK) =>
                {
                    links.insert(id_of(e), text.clone());
                }
                Change::Set(e, the, _) | Change::Unset(e, the) if the == crate::schema::TEXT => {
                    links.remove(&id_of(e));
                }
                _ => {}
            }
        }
    }

    /// The block's text document, read from dialog or started from its
    /// current text.
    /// The block's document, read once. A block with nothing stored yet,
    /// being created with `creating` as its text, starts from that text as
    /// its first change: the version a save naming no heads (`""`) means,
    /// and the text the writer that created it holds.
    async fn open_doc<'a>(
        &self,
        docs: &'a mut crate::text::Docs,
        id: &str,
        creating: Option<&str>,
    ) -> Result<&'a mut crate::text::Doc> {
        use crate::text::{CHANGE_BLOCK, CHANGE_BYTES, DOC, Doc, Mode, bytes};
        if !docs.open.contains_key(id) {
            let loading = std::time::Instant::now();
            let attrs = self.attrs(id).await?;
            let doc = match self.text_mode {
                Mode::AmDoc if attrs.contains_key(DOC) => {
                    Some(Doc::load(bytes(attrs.get(DOC)).context("bad document")?)?)
                }
                Mode::AmChanges => {
                    let mut changes = Vec::new();
                    for change in self.referrers(CHANGE_BLOCK, id).await? {
                        let a = self.attrs(&change).await?;
                        if let Some(b) = bytes(a.get(CHANGE_BYTES)) {
                            changes.push(b.to_vec());
                        }
                    }
                    if changes.is_empty() {
                        None
                    } else {
                        Some(Doc::from_changes(changes)?)
                    }
                }
                _ => None,
            };
            let doc = match doc {
                Some(doc) => doc,
                None => match (attrs.get(crate::schema::TEXT), creating) {
                    (Some(Value::String(text)), _) => Doc::new(id, text)?,
                    (_, Some(text)) if attrs.is_empty() => Doc::new(id, text)?,
                    _ => Doc::new(id, "")?,
                },
            };
            docs.open.insert(id.to_owned(), doc);
            crate::text::profile::add("load", loading);
        }
        Ok(docs.open.get_mut(id).expect("inserted above"))
    }

    /// Merge `text`, typed against `base`, into the block's document. Answers
    /// the merged text and the heads of the writer's own line; `commit`
    /// stores the document.
    pub async fn merge_text(
        &self,
        id: &str,
        base: &[automerge::ChangeHash],
        text: &str,
    ) -> Result<Merged> {
        let mut docs = self.docs.lock().await;
        let doc = self.open_doc(&mut docs, id, None).await?;
        let merged = (|| {
            let before = if base.is_empty() {
                doc.first_heads()?
            } else {
                base.to_vec()
            };
            let own = doc.merge_at(base, text)?;
            let merged = Merged {
                text: doc.text()?,
                own: crate::text::heads_string(&own),
                heads: crate::text::heads_string(&doc.heads()),
            };
            Ok((merged, before, own))
        })();
        match merged {
            Ok((merged, before, after)) => {
                if before != after {
                    docs.steps.push(crate::text::Step {
                        block: id.to_owned(),
                        before,
                        after,
                    });
                }
                Ok(merged)
            }
            Err(e) => {
                docs.open.remove(id);
                Err(e)
            }
        }
    }

    /// The text edits made since they were last taken, in order.
    pub async fn take_steps(&self) -> Vec<crate::text::Step> {
        std::mem::take(&mut self.docs.lock().await.steps)
    }

    /// Make the reverse of `step` on its writer's line and merge it in.
    /// Answers the block's merged text and the reverse as a step, which
    /// undoes it in turn.
    pub async fn reverse(&self, step: &crate::text::Step) -> Result<(String, crate::text::Step)> {
        let mut docs = self.docs.lock().await;
        let doc = self.open_doc(&mut docs, &step.block, None).await?;
        let reversed = (|| {
            let text = doc.text_at(&step.before)?;
            let own = doc.merge_at(&step.after, &text)?;
            Ok((doc.text()?, own))
        })();
        match reversed {
            Ok((text, own)) => Ok((
                text,
                crate::text::Step {
                    block: step.block.clone(),
                    before: step.after.clone(),
                    after: own,
                },
            )),
            Err(e) => {
                docs.open.remove(&step.block);
                Err(e)
            }
        }
    }

    /// The heads of the block's document, if it has been read.
    pub async fn text_heads(&self, id: &str) -> Option<String> {
        let mut docs = self.docs.lock().await;
        docs.open
            .get_mut(id)
            .map(|d| crate::text::heads_string(&d.heads()))
    }

    /// The facts that store each text change in `changes` in its block's
    /// document, and the blocks they belong to.
    async fn document_facts(
        &self,
        docs: &mut crate::text::Docs,
        changes: &[Change],
    ) -> Result<(Vec<Change>, Vec<String>)> {
        use crate::text::{CHANGE_BLOCK, CHANGE_BYTES, DOC, HEADS, Mode, heads_string};
        let mut facts = Vec::new();
        let mut touched = Vec::new();
        for change in changes {
            let Change::Set(e, the, Value::String(text)) = change else {
                continue;
            };
            if the != crate::schema::TEXT {
                continue;
            }
            let id = id_of(e);
            let doc = self.open_doc(docs, &id, Some(text)).await?;
            let before = doc.heads();
            crate::text::profile::time("commit_set", || doc.set(text))?;
            let after = doc.heads();
            if before != after {
                docs.steps.push(crate::text::Step {
                    block: id.clone(),
                    before,
                    after,
                });
            }
            let doc = docs.open.get_mut(&id).expect("opened above");
            let new = crate::text::profile::time("changes", || doc.unpersisted());
            if new.is_empty() {
                continue;
            }
            let encoding = std::time::Instant::now();
            match self.text_mode {
                Mode::AmChanges => {
                    for c in &new {
                        let cid = format!("am{}", &c.hash().to_string()[..30]);
                        facts.push(Change::Set(
                            entity(&cid)?,
                            CHANGE_BLOCK.into(),
                            Value::Entity(e.clone()),
                        ));
                        facts.push(Change::Set(
                            entity(&cid)?,
                            CHANGE_BYTES.into(),
                            Value::Bytes(c.raw_bytes().to_vec()),
                        ));
                    }
                }
                Mode::AmDoc => {
                    facts.push(Change::Set(
                        e.clone(),
                        DOC.into(),
                        Value::Bytes(doc.doc.save()),
                    ));
                }
                _ => {}
            }
            facts.push(Change::Set(
                e.clone(),
                HEADS.into(),
                Value::String(heads_string(&doc.heads())),
            ));
            crate::text::profile::add("encode", encoding);
            touched.push(id);
        }
        Ok((facts, touched))
    }

    /// Write `changes` as they are, in one commit by the server: no text
    /// merging and no link bookkeeping, for facts copied whole from
    /// another workspace (see `compact`). Only `Set` is supported.
    pub async fn commit_raw(&self, changes: Vec<Change>) -> Result<()> {
        let mut instructions = Vec::with_capacity(changes.len());
        for change in changes {
            let Change::Set(of, the, is) = change else {
                anyhow::bail!("a raw commit only sets attributes");
            };
            instructions.push(Instruction::Assert(
                Fact {
                    the: relation(&the)?,
                    of,
                    is,
                    cause: None,
                },
                Cardinality::One,
            ));
        }
        let instructions: Changes = instructions.into_iter().collect();
        let _guard = self.write.lock().await;
        #[allow(deprecated)]
        self.branch
            .transaction()
            .integrate(instructions)
            .commit()
            .publish()
            .perform(self.session.as_ref())
            .await?;
        Ok(())
    }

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
        let mut changes = deduped;
        let _guard = self.write.lock().await;
        let mut docs = self.docs.lock().await;
        let mut documents = Vec::new();
        if self.text_mode.automerge() {
            match self.document_facts(&mut docs, &changes).await {
                Ok((facts, touched)) => {
                    changes.extend(facts);
                    documents = touched;
                }
                Err(e) => {
                    docs.open.clear();
                    return Err(e);
                }
            }
        }
        let mut instructions = Vec::with_capacity(changes.len());
        for change in &changes {
            match change.clone() {
                Change::Set(of, the, is) => instructions.push(Instruction::Assert(
                    Fact {
                        the: relation(&the)?,
                        of,
                        is,
                        cause: None,
                    },
                    Cardinality::One,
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
        let instructions: Changes = instructions.into_iter().collect();
        let writer = self.writer().await?;
        // One process owns the repository and serializes its writes under
        // `self.write`, so the head cannot move between pin and publish.
        let publishing = std::time::Instant::now();
        #[allow(deprecated)]
        let published = self
            .branch
            .transaction()
            .integrate(instructions)
            .commit()
            .publish()
            .perform(writer.as_ref())
            .await;
        crate::text::profile::add("publish", publishing);
        if let Err(e) = published {
            // The documents hold changes dialog did not take: read them again.
            for id in &documents {
                docs.open.remove(id);
            }
            return Err(e.into());
        }
        for id in &documents {
            if let Some(doc) = docs.open.get_mut(id) {
                doc.mark_persisted();
            }
        }
        drop(docs);
        self.note_links(&changes).await;
        Ok(())
    }
}

/// Whether `record` is block or board history.
fn is_block_record(record: &dialog_corpus::history::Record) -> bool {
    let the = record.claim().the.as_str();
    the.starts_with("notion.block/") || the.starts_with("notion.board/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn scratch() -> String {
        let dir = std::env::temp_dir().join(format!("nd-store-{}", crate::model::new_id()));
        dir.to_string_lossy().into_owned()
    }

    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap().flatten() {
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    async fn title(store: &Store) -> Option<Value> {
        store
            .attrs("page1")
            .await
            .unwrap()
            .get("notion.block/text")
            .cloned()
    }

    #[tokio::test]
    async fn it_keeps_writing_where_a_moved_data_directory_now_is() {
        let (from, to) = (scratch(), scratch());
        let page = entity("page1").unwrap();
        let set = |text: &str| {
            vec![Change::Set(
                page.clone(),
                "notion.block/text".into(),
                Value::String(text.into()),
            )]
        };
        {
            let store = Store::open(&from).await.unwrap();
            store.commit(set("before the move")).await.unwrap();
        }
        copy(Path::new(&from), Path::new(&to));
        {
            let store = Store::open(&to).await.unwrap();
            store.commit(set("after the move")).await.unwrap();
        }
        let original = Store::open(&from).await.unwrap();
        assert_eq!(
            title(&original).await,
            Some(Value::String("before the move".into())),
            "the original directory is left as it was"
        );
        let moved = Store::open(&to).await.unwrap();
        assert_eq!(
            title(&moved).await,
            Some(Value::String("after the move".into())),
            "the moved directory holds the write made through it"
        );
        std::fs::remove_dir_all(&from).ok();
        std::fs::remove_dir_all(&to).ok();
    }
}
