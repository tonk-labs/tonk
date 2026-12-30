//! Spaces the released tonk 0.9.5 wrote, moved through the reactor as the
//! worker and the command line tool do it.
//!
//! Native only, as each space is a directory. In a browser the same call runs
//! over IndexedDB.
#![cfg(not(target_arch = "wasm32"))]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::{fs, io};

use anyhow::{Context as _, Result};
use dialog_capability::Subject;
use dialog_corpus::{Cardinality, Fact, Relation, Selector, Statement, Update, Value};
use dialog_effects::storage::{Directory, Location};
use dialog_peer::helpers::{test_grant, test_state, test_system};
use dialog_peer::{OpenCredential, Peer, Session};
use dialog_reactor::{Reactor, ReactorError, RepositoryState, installs};
use dialog_remote_ucan::UcanAddress;
use dialog_repository::{Branch, Repository, RepositoryExt as _, SiteAddress};
use dialog_storage::provider::storage::{CredentialStore, NativeSpace, Storage};
use dialog_varsig::Principal as _;
use futures_util::TryStreamExt as _;
use tempfile::TempDir;
use tonk_library::Bundled;

const GARDEN: &[u8] = include_bytes!("../../tonk-migration/tests/stores/garden.json.zst");

/// A space with a rule of an earlier library, and a page of a person's own at
/// an address they gave it.
const EARLIER: &[u8] = include_bytes!("../../tonk-migration/tests/stores/earlier.json.zst");

/// The branch as it was before the last pet, by the name tonk gave it.
const BEFORE: &str = "restore-5-ddd1fe30e478cb99";

const HOME: &str = "id:tonk/space";

struct Raw(Fact);

impl Statement for Raw {
    fn assert(self, update: &mut impl Update) {
        update.associate(self.0.the, self.0.of, self.0.is, Cardinality::One);
    }

    fn retract(self, update: &mut impl Update) {
        update.dissociate(self.0.the, self.0.of, self.0.is);
    }
}

fn text(the: &str, of: &str, is: &str) -> Result<Raw> {
    Ok(Raw(Fact {
        the: the.parse()?,
        of: of.parse()?,
        is: Value::String(is.to_owned()),
    }))
}

struct Garden {
    peer: Peer<NativeSpace>,
    session: Peer<NativeSpace, Session>,
    root: TempDir,
}

impl Garden {
    async fn open() -> Result<Self> {
        Self::of(GARDEN).await
    }

    async fn of(space: &[u8]) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let mut unpacked = Vec::new();
        let mut packed = ruzstd::decoding::StreamingDecoder::new(space)?;
        io::copy(&mut packed, &mut unpacked)?;
        let files: BTreeMap<String, String> = serde_json::from_slice(&unpacked)?;
        for (path, held) in files {
            let bytes: Vec<u8> = (0..held.len())
                .step_by(2)
                .map(|at| u8::from_str_radix(&held[at..at + 2], 16))
                .collect::<Result<_, _>>()?;
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().context("a file is in a directory")?)?;
            fs::write(path, bytes)?;
        }
        let base = Directory::At(root.path().to_string_lossy().into_owned());
        let credential = OpenCredential::open("peer")
            .at(base.clone())
            .perform(&CredentialStore::<NativeSpace>::default())
            .await?;
        let peer = Peer::new(credential.clone())
            .at(Location::new(base.clone(), "peer"))
            .with(Storage::<NativeSpace>::default().owned_by(test_system().await.did()))
            .space(test_state(&credential.did()))
            .grant(test_grant().await)
            .base(base)
            .await?;
        let session = peer.session(b"test").space(peer.state());
        let session = session.allow(Subject::any()).await?;
        Ok(Self {
            peer,
            session,
            root,
        })
    }

    async fn space(&self) -> Result<Repository> {
        Ok(self
            .peer
            .space("moved")
            .open()
            .perform(&self.session)
            .await?)
    }

    /// A reactor over the space, as each tab's worker and each run of the
    /// command line tool has one of its own.
    async fn reactor(&self) -> Result<Reactor> {
        let reactor =
            Reactor::new(self.peer.credential().clone()).with_libraries(Arc::new(Bundled));
        let state = RepositoryState::new(Arc::new(self.space().await?));
        reactor
            .repos()
            .write()
            .insert("garden".to_owned(), Arc::new(state));
        Ok(reactor)
    }

    async fn branch(&self, name: &str) -> Result<Branch> {
        let space = self.space().await?;
        Ok(space.branch(name).open().perform(&self.session).await?)
    }

    async fn facts(&self, branch: &Branch, the: &str) -> Result<BTreeSet<(String, String)>> {
        let facts = Selector::new().the(the.parse::<Relation>()?);
        let facts = branch.claims().select(facts).to_owned();
        let facts: Vec<Fact> = facts.perform(&self.session).await?.try_collect().await?;
        let facts = facts.into_iter().map(|fact| {
            let is = match fact.is {
                Value::String(text) => text,
                Value::Entity(entity) => entity.to_string(),
                other => format!("{other:?}"),
            };
            (fact.of.to_string(), is)
        });
        Ok(facts.collect())
    }

    /// Every file of the space with what it holds.
    fn stored(&self) -> Result<BTreeMap<String, Vec<u8>>> {
        fn read(at: &Path, into: &mut BTreeMap<String, Vec<u8>>) -> io::Result<()> {
            for entry in fs::read_dir(at)? {
                let path = entry?.path();
                if path.is_dir() {
                    read(&path, into)?;
                } else {
                    into.insert(path.display().to_string(), fs::read(&path)?);
                }
            }
            Ok(())
        }
        let mut stored = BTreeMap::new();
        read(self.root.path(), &mut stored)?;
        Ok(stored)
    }
}

/// The move is one publish, and every later opening finds it done. The
/// library stands in a commit of its own that the record names, its routes
/// and the space's home among it, and nothing of the person's: the next
/// upgrade takes back that commit and no more.
#[tokio::test]
async fn it_moves_a_space_and_records_its_library() -> Result<()> {
    it_moves_and_records(EARLIER).await
}

/// The same for a space whose person changed one of tonk's own views, which
/// others of tonk's views place.
#[tokio::test]
async fn it_moves_a_space_with_a_view_of_tonks_changed() -> Result<()> {
    it_moves_and_records(GARDEN).await
}

async fn it_moves_and_records(space: &[u8]) -> Result<()> {
    let garden = Garden::of(space).await?;
    let reactor = garden.reactor().await?;
    let main = || reactor.repository("garden").branch("main");

    assert!(main().migration_pending(&garden.session).await?);
    let report = main().migrate_once(&garden.session).await?;
    let report = report.context("the space is moved")?;
    assert!(report.entries.iter().any(|entry| entry.became.is_ok()));
    let head = main().acquire(&garden.session).await?.handle().revision();
    assert!(main().migrate_once(&garden.session).await?.is_none());
    assert!(!main().migration_pending(&garden.session).await?);

    let again = garden.reactor().await?;
    let again = again.repository("garden").branch("main");
    assert!(again.migrate_once(&garden.session).await?.is_none());
    let branch = garden.branch("main").await?;
    assert_eq!(
        branch.revision(),
        head,
        "a second opening publishes nothing"
    );

    let installed = installs::installed(&branch, &garden.session)
        .await
        .map_err(anyhow::Error::msg)?;
    let [core] = &installed[..] else {
        panic!("one library is recorded: {installed:?}");
    };
    assert_eq!(core.source, installs::SPACE);
    assert!(core.complete);
    let library = installs::written(&branch, &core.version, &garden.session)
        .await
        .map_err(anyhow::Error::msg)?;
    let says = |the: &str, of: &str| {
        library
            .iter()
            .any(|fact| fact.the.as_str() == the && fact.of.as_str() == of)
    };
    assert!(says("db.name/referent", HOME), "the home is the library's");
    let of_the_person = library
        .iter()
        .find(|fact| fact.the.as_str().starts_with("xyz.pets"));
    assert!(of_the_person.is_none(), "{of_the_person:?}");

    // Every page a space has at first is found, under what it is called now.
    let paths = garden.facts(&branch, "xyz.tonk.route/path").await?;
    let pages = garden.facts(&branch, "xyz.tonk.route/concept").await?;
    for (path, page) in [
        ("/", "xyz.tonk.workspace/shell:"),
        ("/{*model}", "xyz.tonk.directory/route:"),
        ("/{*entity}@{*model}", "xyz.tonk.artifact/route:"),
        ("/{*entity}@{*model}!{*view}", "xyz.tonk.adhoc/route:"),
    ] {
        let at = paths.iter().filter(|(_, at)| at == path);
        let at: Vec<&str> = at.map(|(route, _)| route.as_str()).collect();
        let [at] = at[..] else {
            panic!("{path} is routed once: {at:?}");
        };
        assert!(pages.contains(&(at.to_owned(), page.to_owned())), "{path}");
    }
    let home = garden.facts(&branch, "db.name/referent").await?;
    let home: Vec<_> = home.iter().filter(|(of, _)| of == HOME).collect();
    assert_eq!(home, [&(HOME.to_owned(), "xyz.tonk/blank:".to_owned())]);
    Ok(())
}

/// Two tabs, each with a worker of its own, open the space at once. Both find
/// it moved, to one head.
#[tokio::test]
async fn it_moves_to_one_head_for_two_that_open_it() -> Result<()> {
    let garden = Garden::open().await?;
    let (one, two) = (garden.reactor().await?, garden.reactor().await?);
    let one = one.repository("garden").branch("main");
    let two = two.repository("garden").branch("main");
    let (first, second) = tokio::join!(
        one.migrate_once(&garden.session),
        two.migrate_once(&garden.session)
    );
    let (first, second) = (first?, second?);
    // Both can have made it: over one head they write the same commits, and
    // the second publish finds its own head there.
    assert!(first.is_some() || second.is_some());
    let (one, two) = (one.acquire(&garden.session), two.acquire(&garden.session));
    let (one, two) = tokio::try_join!(one, two)?;
    assert_eq!(one.handle().revision(), two.handle().revision());
    let branch = garden.branch("main").await?;
    let installed = installs::installed(&branch, &garden.session).await;
    assert_eq!(installed.map_err(anyhow::Error::msg)?.len(), 1);
    Ok(())
}

/// A branch another one is the upstream of pulls it before it moves: what was
/// written there and here since they parted is in the space that moved, and
/// what was written here is not sent on by the move.
#[tokio::test]
async fn it_pulls_before_it_moves() -> Result<()> {
    let garden = Garden::open().await?;
    let device = garden.branch("device").await?;
    let before = garden.branch(BEFORE).await?.revision().context("a head")?;
    device.reset(before).perform(&garden.session).await?;
    let main = garden.branch("main").await?;
    device.set_upstream(&main).perform(&garden.session).await?;
    let names = "xyz.pets.pet/name";
    let late = garden.facts(&main, names).await?;
    assert_ne!(garden.facts(&device, names).await?, late);
    let served = main.revision();

    let reactor = garden.reactor().await?;
    let opened = reactor.repository("garden").branch("device");
    assert!(opened.migrate_once(&garden.session).await?.is_some());

    let device = garden.branch("device").await?;
    assert_eq!(garden.facts(&device, names).await?, late);
    assert_eq!(garden.branch("main").await?.revision(), served);
    Ok(())
}

/// With its server out of reach a space is not moved: it says so, to who
/// opens it and to who saves, and it stays byte for byte what 0.5 stored, a
/// change not sent yet among it. It reads all the while.
#[tokio::test]
async fn it_writes_nothing_while_its_server_is_out_of_reach() -> Result<()> {
    let garden = Garden::open().await?;
    let main = garden.branch("main").await?;
    let address = SiteAddress::Ucan(UcanAddress::new("http://127.0.0.1:9"));
    let subject = garden.peer.did();
    let replica = tonk_account::peer::connect(address, subject, &garden.session).await?;
    let upstream = replica
        .branch("main")
        .open()
        .perform(&garden.session)
        .await?;
    main.set_upstream(upstream).perform(&garden.session).await?;
    let stored = garden.stored()?;

    let reactor = garden.reactor().await?;
    let opened = || reactor.repository("garden").branch("main");
    let refused = opened().migrate_once(&garden.session).await;
    assert!(
        matches!(refused, Err(ReactorError::Waits { .. })),
        "{refused:?}"
    );
    let saved = opened()
        .transaction()
        .assert(text("xyz.pets.pet/name", "id:late", "Late")?)
        .commit()
        .perform(&garden.session)
        .await;
    assert!(
        matches!(saved, Err(ReactorError::Waits { .. })),
        "{:?}",
        saved.err()
    );
    let held = garden.stored()?;
    let changed = held
        .iter()
        .filter(|(path, now)| stored.get(*path) != Some(now));
    let changed: Vec<_> = changed.map(|(path, _)| path).collect();
    assert!(changed.is_empty(), "{changed:?}");
    assert_eq!(held.len(), stored.len());

    let branch = garden.branch("main").await?;
    assert!(!garden.facts(&branch, "xyz.pets.pet/name").await?.is_empty());
    Ok(())
}
