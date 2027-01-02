//! Spaces the released tonk 0.9.5 wrote, moved through the reactor as the
//! worker and the command line tool do it.
//!
//! Native only, as each space is a directory. In a browser the same call runs
//! over IndexedDB.
#![cfg(not(target_arch = "wasm32"))]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::{fs, io};

use anyhow::{Context as _, Result};
use base58::ToBase58 as _;
use dialog_capability::access::{AuthorizeError, Recourse};
use dialog_capability::identity::{Fields, READS_UP_TO};
use dialog_capability::{Did, Subject};
use dialog_corpus::{Cardinality, Changes, Fact, Relation, Selector, Statement, Update, Value};
use dialog_effects::authority::{Attest, Identify};
use dialog_effects::prelude::*;
use dialog_effects::storage::{Directory, Location};
use dialog_notation::{Analyzer, answer, apply, check_on};
use dialog_peer::helpers::{test_grant, test_state, test_system};
use dialog_peer::{OpenCredential, Peer, Session};
use dialog_reactor::trial::{Asked, Converting, is_unconverted, takes};
use dialog_reactor::{
    BranchOpenProvider, Libraries, LoadProvider, MoveProvider, Reactor, ReactorError, Report,
    RepositoryState, SettleProvider, Waiting, installs, is_kept,
};
use dialog_remote_ucan::UcanAddress;
use dialog_remote_ucan::helpers::UcanServer;
use dialog_repository::helpers::{Counting, Failing, Order, arrive};
use dialog_repository::{
    Branch, ConnectedBranch, Download, PushError, Repository, RepositoryExt as _,
    RepositoryMemoryExt as _, SiteAddress, Upstream, registry,
};
use dialog_storage::provider::storage::{CredentialStore, NativeSpace, Storage};
use dialog_varsig::Principal as _;
use futures_util::future::BoxFuture;
use futures_util::{FutureExt as _, TryStreamExt as _};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tonk_document::Stored;
use tonk_document::paths::Paths;
use tonk_library::Bundled;
use tonk_migration::{Kept, MigrationError, needed};

const GARDEN: &[u8] = include_bytes!("../../tonk-migration/tests/stores/garden.json.zst");

/// A space with a rule of an earlier library, and a page of a person's own at
/// an address they gave it.
const EARLIER: &[u8] = include_bytes!("../../tonk-migration/tests/stores/earlier.json.zst");

/// The space `stores/table.sh` makes: tonk's `table.yaml` put in by hand.
const TABLE: &[u8] = include_bytes!("stores/table.json.zst");

/// The account of `stores/account.rs`, which synced with a service and names a
/// space. A branch of its profile, it holds no library.
const ACCOUNT: &[u8] = include_bytes!("stores/account.json.zst");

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

/// A server that answers every request with `reason`.
async fn refusing(reason: &AuthorizeError) -> Result<String> {
    let body = serde_json::to_string(reason)?;
    let service = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", service.local_addr()?);
    tokio::spawn(async move {
        while let Ok((mut asked, _)) = service.accept().await {
            let mut request = vec![0; 1 << 16];
            let _ = asked.read(&mut request).await;
            let length = body.len();
            let answer = format!(
                "HTTP/1.1 403 Forbidden\r\ncontent-type: application/json\r\n\
                 content-length: {length}\r\nconnection: close\r\n\r\n{body}"
            );
            let _ = asked.write_all(answer.as_bytes()).await;
        }
    });
    Ok(endpoint)
}

struct Garden {
    peer: Peer<NativeSpace>,
    session: Peer<NativeSpace, Session>,
    root: Arc<TempDir>,
}

impl Garden {
    /// What moving `main` comes to where its server answers every request
    /// with `reason`.
    async fn refused_with(&self, reason: &AuthorizeError) -> Result<Option<Report>, ReactorError> {
        let endpoint = refusing(reason).await.expect("a server that refuses");
        self.serve("main", &endpoint).await.expect("it is served");
        let reactor = self.reactor().await.expect("a reactor");
        let opened = reactor.repository("garden").branch("main");
        opened.migrate_once(&self.session).await
    }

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
        Self::opened(Arc::new(root)).await
    }

    /// The space at `root` as a process that starts opens it: nothing is held
    /// in memory yet.
    async fn opened(root: Arc<TempDir>) -> Result<Self> {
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

    /// The same space on another device, byte for byte.
    async fn copy(&self) -> Result<Self> {
        let root = tempfile::tempdir()?;
        for (path, held) in self.stored()? {
            let path = Path::new(&path).strip_prefix(self.root.path())?;
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().context("a file is in a directory")?)?;
            fs::write(path, held)?;
        }
        Self::opened(Arc::new(root)).await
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
        self.reactor_with(Arc::new(Converting(Bundled))).await
    }

    async fn reactor_with(&self, libraries: Arc<dyn Libraries>) -> Result<Reactor> {
        let reactor = Reactor::new(self.peer.credential().clone()).with_libraries(libraries);
        let state = RepositoryState::new(Arc::new(self.space().await?));
        reactor
            .repos()
            .write()
            .insert("garden".to_owned(), Arc::new(state));
        Ok(reactor)
    }

    /// A session that has no proof for any space, as before its person signs
    /// in.
    async fn unproven(&self) -> Result<Peer<NativeSpace, Session>> {
        Ok(self
            .peer
            .session(b"unproven")
            .space(self.peer.state())
            .await?)
    }

    /// Have the branch `name` synced with `main` of a service at `endpoint`.
    async fn serve(&self, name: &str, endpoint: &str) -> Result<Branch> {
        self.follow(name, self.peer.did(), endpoint).await
    }

    /// Have the branch `name` synced with `main` of `subject` there.
    async fn follow(&self, name: &str, subject: Did, endpoint: &str) -> Result<Branch> {
        let main = self.branch(name).await?;
        let upstream = self.served_at(subject, endpoint).await?;
        main.set_upstream(upstream).perform(&self.session).await?;
        Ok(main)
    }

    /// Have the branch `name` synced with the service at `endpoint` and no
    /// longer with the one at `before`, as where one server answers otherwise
    /// than before.
    async fn serve_instead(&self, name: &str, before: &str, endpoint: &str) -> Result<Branch> {
        let main = self.branch(name).await?;
        let left = self.served_at(self.peer.did(), before).await?;
        main.unset_upstream(left).perform(&self.session).await?;
        self.serve(name, endpoint).await
    }

    /// `main` of `subject` at the service at `endpoint`.
    async fn served_at(&self, subject: Did, endpoint: &str) -> Result<ConnectedBranch> {
        let address = SiteAddress::Ucan(UcanAddress::new(endpoint));
        let replica = tonk_account::peer::connect(address, subject, &self.session).await?;
        Ok(replica.branch("main").open().perform(&self.session).await?)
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

/// A page of a person's own opens at the address of one of tonk's, as it did
/// before the move, though the move writes tonk's after it.
#[tokio::test]
async fn it_opens_a_persons_page_at_an_address_of_tonks() -> Result<()> {
    let garden = Garden::open().await?;
    let mine = "id:route/mine";
    let main = garden.branch("main").await?;
    let pages = garden.facts(&main, "xyz.tonk.route/concept").await?;
    let page = pages.into_iter().next().context("a page")?.1;
    let concept = Raw(Fact {
        the: "xyz.tonk.route/concept".parse()?,
        of: mine.parse()?,
        is: Value::Entity(page.parse()?),
    });
    let path = text("xyz.tonk.route/path", mine, "/notebook")?;
    write_all_earlier(&garden, &main, [path, concept]).await?;

    let reactor = garden.reactor().await?;
    let main = reactor.repository("garden").branch("main");
    main.migrate_once(&garden.session)
        .await?
        .context("it moves")?;
    let branch = garden.branch("main").await?;
    let opened = Paths::of(&branch, &garden.session).await?.open("/notebook");
    let opened = opened.context("the address opens")?;
    assert_ne!(opened.page.name.as_str(), "xyz.tonk.notebook/index-route:");
    Ok(())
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
    let paths = Paths::of(&branch, &garden.session).await?;
    for (path, page) in [
        ("/", "xyz.tonk.workspace/shell:"),
        ("/table", "xyz.tonk.directory/route:"),
        ("/id:x@table", "xyz.tonk.artifact/route:"),
        ("/id:x@table!row", "xyz.tonk.adhoc/route:"),
    ] {
        let opened = paths.open(path).with_context(|| format!("{path} opens"))?;
        assert_eq!(opened.page.concept.as_str(), page, "{path}");
    }
    let home = garden.facts(&branch, "db.name/referent").await?;
    let home: Vec<_> = home.iter().filter(|(of, _)| of == HOME).collect();
    assert_eq!(home, [&(HOME.to_owned(), "xyz.tonk/blank:".to_owned())]);
    Ok(())
}

/// Of a newer library, the view a person changed is told as one that gives
/// way: installed whole and that taken back, theirs is the one that draws.
#[tokio::test]
async fn it_leaves_a_changed_view_to_draw_through_an_upgrade() -> Result<()> {
    let garden = Garden::open().await?;
    let reactor = garden.reactor().await?;
    let opened = reactor.repository("garden").branch("main");
    assert!(opened.migrate_once(&garden.session).await?.is_some());
    let branch = garden.branch("main").await?;
    let derives = "dialog.rule/derives";
    let theirs = garden.facts(&branch, derives).await?;

    let env = &garden.session;
    let core = installs::installed(&branch, env).await;
    let core = core.map_err(anyhow::Error::msg)?;
    let shipped = installs::written(&branch, &core[0].version, env).await;
    let shipped = shipped.map_err(anyhow::Error::msg)?;
    let beside = installs::given_way(&branch, installs::SPACE, &shipped, env).await;
    let beside = beside.map_err(anyhow::Error::msg)?;
    assert!(!beside.is_empty());

    let library = Stored(shipped);
    let upgraded = branch.transaction().assert(library).commit();
    let upgraded = upgraded.perform(env).await?;
    let upgraded = upgraded.transaction().retract(Stored(beside)).commit();
    upgraded.perform(env).await?.publish().perform(env).await?;
    let branch = garden.branch("main").await?;
    assert_eq!(garden.facts(&branch, derives).await?, theirs);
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
/// both have it then: the move is there once it is here.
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
    let main = garden.branch("main").await?;
    assert_ne!(main.revision(), served);
    assert_eq!(main.revision(), device.revision());
    Ok(())
}

/// The libraries, with something that happens while a move reads the main one
/// of them: after its pull, and before it is sent. One thing at each try.
struct Meanwhile(tokio::sync::Mutex<VecDeque<BoxFuture<'static, ()>>>);

impl Meanwhile {
    fn new(happens: impl Future<Output = ()> + Send + 'static) -> Arc<Self> {
        Self::each([happens.boxed()])
    }

    fn each(happens: impl IntoIterator<Item = BoxFuture<'static, ()>>) -> Arc<Self> {
        Arc::new(Self(tokio::sync::Mutex::new(happens.into_iter().collect())))
    }

    async fn is_over(&self) -> bool {
        self.0.lock().await.is_empty()
    }
}

#[async_trait::async_trait]
impl Libraries for Meanwhile {
    async fn text(&self, source: &str) -> Result<String, String> {
        if source == installs::SPACE {
            let happens = self.0.lock().await.pop_front();
            if let Some(happens) = happens {
                happens.await;
            }
        }
        Converting(Bundled).text(source).await
    }

    fn converts(&self, asked: &Asked) -> bool {
        Converting(Bundled).converts(asked)
    }
}

/// Two devices open a space at the same time, and the other one's move reaches
/// the server first. This one's is refused, and it takes the other's: the
/// space is moved once.
#[tokio::test]
async fn it_takes_the_move_of_a_device_that_was_first() -> Result<()> {
    let garden = Garden::open().await?;
    let server = UcanServer::start(1 << 24).await?;
    let other = garden.copy().await?;
    garden.serve("main", &server.endpoint).await?;
    other.serve("main", &server.endpoint).await?;
    let other = Arc::new(other);
    let first = other.clone();
    let meanwhile = Meanwhile::new(async move {
        let reactor = first.reactor().await.expect("a reactor");
        let opened = reactor.repository("garden").branch("main");
        let moved = opened.migrate_once(&first.session).await;
        assert!(moved.expect("it moves").is_some());
    });

    let reactor = garden.reactor_with(meanwhile.clone()).await?;
    let opened = reactor.repository("garden").branch("main");
    opened.migrate_once(&garden.session).await?;
    assert!(meanwhile.is_over().await);

    let (mine, theirs) = (garden.branch("main").await?, other.branch("main").await?);
    assert!(!mine.needs_migration(&garden.session).await?);
    assert!(mine.revision().is_some());
    assert_eq!(mine.revision(), theirs.revision());
    Ok(())
}

/// Another device is first with its move, and is first again with an edit when
/// this one tries once more. This one holds an edit it never sent, so by then
/// its branch is a merge: one that has been moved, by what it holds, and is
/// still to be moved here. It goes round again, and has all three.
#[tokio::test]
async fn it_moves_where_another_device_is_first_twice() -> Result<()> {
    let names = "xyz.pets.pet/name";
    let garden = Arc::new(Garden::open().await?);
    let server = UcanServer::start(1 << 24).await?;
    let before = garden.branch(BEFORE).await?;
    let sent = garden.facts(&before, names).await?;
    let mine = garden.serve("main", &server.endpoint).await?;
    // The released tonk wrote the last pet, which no other device has.
    let unsent = garden.facts(&mine, names).await?;
    assert!(!unsent.is_subset(&sent), "{unsent:?}");
    let other = garden.branch("other").await?;
    let before = before.revision().context("a head")?;
    other.reset(before).perform(&garden.session).await?;

    let first = garden.clone();
    let moves = async move {
        let reactor = first.reactor().await.expect("a reactor");
        let opened = reactor.repository("garden").branch("other");
        let moved = opened.migrate_once(&first.session).await;
        assert!(moved.expect("it moves").is_some());
        let other = first.serve("other", &server.endpoint).await;
        let other = other.expect("it is served");
        let pushed = other.push().perform(&first.session).await;
        pushed.expect("its move is sent");
    };
    let again = garden.clone();
    let edits = async move {
        let reactor = again.reactor().await.expect("a reactor");
        let opened = || reactor.repository("garden").branch("other");
        let edit = text(names, "id:theirs", "Theirs").expect("a fact");
        let edit = opened().transaction().assert(edit).commit();
        edit.perform(&again.session).await.expect("it is saved");
        let pushed = opened().push().perform(&again.session).await;
        pushed.expect("its edit is sent");
    };
    let meanwhile = Meanwhile::each([moves.boxed(), edits.boxed()]);

    let reactor = garden.reactor_with(meanwhile.clone()).await?;
    let opened = reactor.repository("garden").branch("main");
    let moved = opened.migrate_once(&garden.session);
    let moved = tokio::time::timeout(std::time::Duration::from_secs(60), moved);
    moved.await.context("the move ends")??;
    assert!(meanwhile.is_over().await);

    let mine = garden.branch("main").await?;
    assert!(!mine.needs_migration(&garden.session).await?);
    let mut all = unsent;
    all.insert(("id:theirs".to_owned(), "Theirs".to_owned()));
    assert_eq!(garden.facts(&mine, names).await?, all);
    Ok(())
}

/// What stands before a server and lets nobody through while it is closed, or
/// answers that the device's access was revoked, or that the account behind
/// the space was never confirmed. While it is slow, who asks waits.
#[derive(Clone)]
struct Gate {
    endpoint: String,
    state: Arc<AtomicU8>,
}

impl Gate {
    const OPEN: u8 = 0;
    const CLOSED: u8 = 1;
    const REVOKED: u8 = 2;
    const UNCONFIRMED: u8 = 3;
    const SLOW: u8 = 4;

    fn is(&self, state: u8) {
        self.state.store(state, Ordering::SeqCst);
    }

    async fn before(server: &UcanServer) -> Result<Self> {
        let listens = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listens.local_addr()?);
        let behind = server.endpoint.trim_start_matches("http://");
        let behind = behind.trim_end_matches('/').to_owned();
        let state = Arc::new(AtomicU8::new(Self::OPEN));
        let gate = Self {
            endpoint,
            state: state.clone(),
        };
        tokio::spawn(async move {
            while let Ok((asked, _)) = listens.accept().await {
                tokio::spawn(Self::pass(asked, behind.clone(), state.clone()));
            }
        });
        Ok(gate)
    }

    async fn pass(mut asked: tokio::net::TcpStream, behind: String, state: Arc<AtomicU8>) {
        let answers = match state.load(Ordering::SeqCst) {
            Self::REVOKED => Some(AuthorizeError::Revoked {
                subject: test_system().await.did(),
                certificate: None,
                revocation: None,
            }),
            Self::UNCONFIRMED => Some(AuthorizeError::Declined {
                recourse: Recourse::Retry,
                reason: "the subject's own registration awaits email activation".into(),
            }),
            _ => None,
        };
        if let Some(reason) = answers {
            let body = serde_json::to_string(&reason).expect("a reason is written");
            let mut request = vec![0; 1 << 16];
            let _ = asked.read(&mut request).await;
            let length = body.len();
            let answer = format!(
                "HTTP/1.1 403 Forbidden\r\ncontent-type: application/json\r\n\
                 content-length: {length}\r\nconnection: close\r\n\r\n{body}"
            );
            let _ = asked.write_all(answer.as_bytes()).await;
            return;
        }
        while state.load(Ordering::SeqCst) == Self::SLOW {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        // One that was let through before is cut off as well.
        let shut = async {
            while state.load(Ordering::SeqCst) == Self::OPEN {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        };
        let passes = async {
            if let Ok(mut served) = tokio::net::TcpStream::connect(behind).await {
                let _ = tokio::io::copy_bidirectional(&mut asked, &mut served).await;
            }
        };
        tokio::select! {
            () = passes => {}
            () = shut => {}
        }
    }
}

/// The server is lost after the pull and before it took the move: the space
/// waits for it as it would have without the pull, and stays what 0.5 stored.
#[tokio::test]
async fn it_waits_where_its_server_is_lost_before_it_took_the_move() -> Result<()> {
    let garden = Garden::open().await?;
    let service = UcanServer::start(1 << 24).await?;
    let gate = Gate::before(&service).await?;
    let branch = garden.serve("main", &gate.endpoint).await?;
    let before = branch.revision();

    let closes = gate.clone();
    let meanwhile = Meanwhile::new(async move { closes.is(Gate::CLOSED) });
    let reactor = garden.reactor_with(meanwhile.clone()).await?;
    let opened = || reactor.repository("garden").branch("main");
    let refused = opened().migrate_once(&garden.session).await;
    assert!(
        matches!(refused, Err(ReactorError::Waits { refused: false, .. })),
        "{refused:?}"
    );
    assert!(meanwhile.is_over().await);
    let branch = garden.branch("main").await?;
    assert_eq!(branch.revision(), before);
    assert!(branch.needs_migration(&garden.session).await?);

    // Once it is back the next try moves it.
    gate.is(Gate::OPEN);
    let state = opened().acquire(&garden.session).await?.state;
    state.retry_migration();
    assert!(opened().migrate_once(&garden.session).await?.is_some());
    Ok(())
}

/// A move that takes long to send is shown from a branch beside it, with what
/// was not sent, and the space stays as it was until its server has the move.
/// Then the space itself is shown.
#[tokio::test]
async fn it_shows_what_is_here_while_the_move_is_sent() -> Result<()> {
    let garden = Garden::open().await?;
    let service = UcanServer::start(1 << 24).await?;
    let gate = Gate::before(&service).await?;
    let main = garden.serve("main", &gate.endpoint).await?;
    write_earlier(&garden, &main, "Unsent").await?;
    let before = main.revision();
    let names = "xyz.pets.pet/name";
    let unsent = ("pet:Unsent".to_owned(), "Unsent".to_owned());

    let slows = gate.clone();
    let meanwhile = Meanwhile::new(async move { slows.is(Gate::SLOW) });
    let reactor = garden.reactor_with(meanwhile.clone()).await?;
    let opened = || reactor.repository("garden").branch("main");
    let state = opened().acquire(&garden.session).await?.state;
    assert!(!state.sends_slowly(), "nothing is moved yet");
    assert_eq!(state.waiting(), None);

    let moves = async { opened().migrate_once(&garden.session).await };
    let shown = async {
        while !meanwhile.is_over().await {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        let (told, ended) = (state.refused(), state.move_ended());
        assert!(state.sends_slowly());
        told.await;
        assert_eq!(state.waiting(), Some(Waiting::Sending));
        let aside = opened().read_aside(&garden.session).await?;
        let aside = aside.context("it is read from a branch of its own")?;
        let read = garden.branch(&aside).await?;
        assert!(!read.needs_migration(&garden.session).await?);
        assert!(garden.facts(&read, names).await?.contains(&unsent));
        assert!(state.is_migrating(), "it ended while its server was slow");
        assert_eq!(garden.branch("main").await?.revision(), before);
        gate.is(Gate::OPEN);
        ended.await;
        anyhow::Ok(())
    };
    let (moved, shown) = tokio::join!(moves, shown);
    shown?;
    assert!(moved?.is_some());
    assert_eq!(state.waiting(), None);
    assert_eq!(opened().read_aside(&garden.session).await?, None);
    let main = garden.branch("main").await?;
    assert!(!main.needs_migration(&garden.session).await?);
    assert!(garden.facts(&main, names).await?.contains(&unsent));
    Ok(())
}

/// A space whose server could not be reached stays as it is for everyone who
/// opens it: a read doesn't try again. A pull that reaches the server does,
/// without a new worker, and what the person saves next goes through.
#[tokio::test]
async fn it_moves_once_a_pull_reaches_its_server() -> Result<()> {
    let garden = Garden::open().await?;
    let service = UcanServer::start(1 << 24).await?;
    let gate = Gate::before(&service).await?;
    let before = garden.serve("main", &gate.endpoint).await?.revision();
    gate.is(Gate::CLOSED);

    let reactor = garden.reactor().await?;
    let opened = || reactor.repository("garden").branch("main");
    let waits = |refused: &Result<Option<Report>, ReactorError>| {
        matches!(refused, Err(ReactorError::Waits { refused: false, .. }))
    };
    let refused = opened().migrate_once(&garden.session).await;
    assert!(waits(&refused), "{refused:?}");

    gate.is(Gate::OPEN);
    opened().migrate_once(&garden.session).await?;
    let branch = garden.branch("main").await?;
    assert_eq!(branch.revision(), before, "a read tries it again");

    let pull = opened().pull(Download::MinimalRanges);
    pull.perform(&garden.session).await?;
    let moved = opened().migrate_once(&garden.session).await?;
    assert!(moved.is_some(), "the pull has it tried again");
    let late = text("xyz.pets.pet/name", "id:late", "Late")?;
    let save = opened().transaction().assert(late).commit();
    save.perform(&garden.session).await?;
    let branch = garden.branch("main").await?;
    assert!(!branch.needs_migration(&garden.session).await?);
    let names = garden.facts(&branch, "xyz.pets.pet/name").await?;
    assert!(names.contains(&("id:late".to_owned(), "Late".to_owned())));
    Ok(())
}

/// An account that was never confirmed is served nothing, and no other device
/// of it was: what it holds moves without its server, for it has to open to be
/// confirmed. What is there is sent once it is.
#[tokio::test]
async fn it_moves_alone_while_its_account_was_never_confirmed() -> Result<()> {
    let garden = Garden::open().await?;
    let service = UcanServer::start(1 << 24).await?;
    let gate = Gate::before(&service).await?;
    garden.serve("main", &gate.endpoint).await?;
    gate.is(Gate::UNCONFIRMED);

    let reactor = garden.reactor().await?;
    let opened = || reactor.repository("garden").branch("main");
    assert!(opened().migrate_once(&garden.session).await?.is_some());
    let branch = garden.branch("main").await?;
    assert!(!branch.needs_migration(&garden.session).await?);

    gate.is(Gate::OPEN);
    let branch = garden.branch("main").await?;
    branch.push().perform(&garden.session).await?;
    let names = "xyz.pets.pet/name";
    let held = garden.facts(&branch, names).await?;
    let device = garden.serve("device", &gate.endpoint).await?;
    device
        .pull(Download::MinimalRanges)
        .perform(&garden.session)
        .await?;
    let device = garden.branch("device").await?;
    assert_eq!(garden.facts(&device, names).await?, held);
    Ok(())
}

/// A branch that no account speaks for was asked for, and then follows one: a
/// person converts what is on the device, and signs in there after. The account
/// is another's to ask about, and is not taken in.
#[tokio::test]
async fn it_asks_again_where_the_branch_follows_an_account_since() -> Result<()> {
    let garden = Garden::of(ACCOUNT).await?;
    let env = &garden.session;
    let main = garden.branch("main").await?;
    let head = main.revision().context("a head")?;
    let alone = garden.branch("alone").await?;
    alone.reset(head.clone()).perform(env).await?;
    let asked = Arc::new(AskedFor(Asked::of(&alone)));
    takes(&*asked, &Asked::of(&alone), &head)?;

    let account = dialog_varsig::did!("key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK");
    let alone = garden
        .follow("alone", account, "http://127.0.0.1:9")
        .await?;
    let taken = takes(&*asked, &Asked::of(&alone), &head);
    assert!(matches!(taken, Err(ReactorError::Held { .. })), "{taken:?}");
    let reactor = garden.reactor().await?.with_libraries(asked);
    let opened = reactor.repository("garden").branch("alone");
    let held = opened.may_sync(env).await;
    assert!(matches!(held, Err(ReactorError::Held { .. })), "{held:?}");
    let held = opened.migrate_once(env).await;
    assert!(matches!(held, Err(ReactorError::Held { .. })), "{held:?}");
    assert_eq!(garden.branch("alone").await?.revision(), Some(head));
    Ok(())
}

/// Something else that has the same branch open, as a sign-in has, moves its
/// head after the reactor opened it. The pull before the move takes up the head
/// that stands now, and the branch isn't kept waiting for a server that
/// answered.
#[tokio::test]
async fn it_takes_up_a_head_that_moved_since_the_branch_was_opened() -> Result<()> {
    let garden = Garden::open().await?;
    let device = garden.branch("device").await?;
    let before = garden.branch(BEFORE).await?.revision().context("a head")?;
    device.reset(before).perform(&garden.session).await?;
    let main = garden.branch("main").await?;
    device.set_upstream(&main).perform(&garden.session).await?;
    let names = "xyz.pets.pet/name";
    let late = garden.facts(&main, names).await?;

    let reactor = garden.reactor().await?;
    let opened = reactor.repository("garden").branch("device");
    let held = opened.acquire(&garden.session).await?;
    let elsewhere = Garden::opened(garden.root.clone()).await?;
    let other = elsewhere.reactor().await?;
    let other = other.repository("garden").branch("device");
    assert!(other.migrate_once(&elsewhere.session).await?.is_some());
    let moved = other.acquire(&elsewhere.session).await?;
    let moved = moved.handle().revision();
    assert_ne!(held.handle().revision(), moved);

    opened.migrate_once(&garden.session).await?;
    assert_eq!(held.handle().revision(), moved);
    assert_eq!(garden.facts(held.handle(), names).await?, late);
    Ok(())
}

/// With its server out of reach a space is not moved: it says so, to who
/// opens it and to who saves, and it stays byte for byte what 0.5 stored, a
/// change not sent yet among it. It reads all the while.
#[tokio::test]
async fn it_writes_nothing_while_its_server_is_out_of_reach() -> Result<()> {
    let garden = Garden::open().await?;
    garden.serve("main", "http://127.0.0.1:9").await?;
    let stored = garden.stored()?;

    let reactor = garden.reactor().await?;
    let opened = || reactor.repository("garden").branch("main");
    let refused = opened().migrate_once(&garden.session).await;
    assert!(
        matches!(refused, Err(ReactorError::Waits { refused: false, .. })),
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

/// Another device put a head at the server that no release can use. One that
/// synced with that server before sets it aside, as every pull does, and is
/// not kept waiting for it.
#[tokio::test]
async fn it_moves_past_a_damaged_head_at_its_server() -> Result<()> {
    let garden = Garden::open().await?;
    let server = UcanServer::start(1 << 24).await?;
    let other = garden.copy().await?;
    let main = garden.serve("main", &server.endpoint).await?;
    let synced = main.revision().context("a head")?.tree;
    let upstream = main.upstreams().iter().next().cloned();
    let upstream = upstream.context("an upstream")?.with_tree(synced);
    let tracking = garden.space().await?.branch("main").tracking();
    tracking.resolve().perform(&garden.session).await?;
    let mut synced = tracking.content().unwrap_or_default();
    synced.record(&upstream);
    tracking.publish(synced).perform(&garden.session).await?;
    other.serve("main", &server.endpoint).await?;
    let reactor = other.reactor().await?;
    let opened = reactor.repository("garden").branch("main");
    opened.migrate_once(&other.session).await?;
    let moved = other.branch("main").await?;
    let mut head = moved.revision().context("a head")?;
    head.signature[7] ^= 1;
    let served = other.served_at(other.peer.did(), &server.endpoint).await?;
    served.fetch().perform(&other.session).await?;
    served.publish(head).perform(&other.session).await?;

    let reactor = garden.reactor().await?;
    let opened = reactor.repository("garden").branch("main");
    let moved = opened.migrate_once(&garden.session).await;
    assert!(moved?.is_some());
    Ok(())
}

/// Its server takes the connection and never answers. That is said in the end,
/// as where it is out of reach, and nothing is written.
#[tokio::test(start_paused = true)]
async fn it_says_that_its_server_does_not_answer() -> Result<()> {
    let garden = Garden::open().await?;
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", silent.local_addr()?);
    let _held = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((asked, _)) = silent.accept().await {
            held.push(asked);
        }
    });
    let before = garden.serve("main", &endpoint).await?.revision();
    let reactor = garden.reactor().await?;
    let opened = reactor.repository("garden").branch("main");
    let refused = opened.migrate_once(&garden.session).await;
    assert!(
        matches!(&refused, Err(ReactorError::Waits { refused: false, reason })
            if reason.contains("does not answer")),
        "{refused:?}"
    );
    assert_eq!(garden.branch("main").await?.revision(), before);
    Ok(())
}

/// Without a proof for its space a device does not move it, as signing in may
/// bring one. Once there is one the space is pulled first: here another device
/// has moved it by then, and what it had more is there.
#[tokio::test]
async fn it_waits_for_a_proof_and_pulls_before_it_moves() -> Result<()> {
    let garden = Garden::open().await?;
    let before = garden.branch(BEFORE).await?.revision().context("a head")?;
    let device = garden.branch("device").await?;
    device
        .reset(before.clone())
        .perform(&garden.session)
        .await?;

    let server = UcanServer::start(1 << 24).await?;
    let reactor = garden.reactor().await?;
    let other = reactor.repository("garden").branch("main");
    assert!(other.migrate_once(&garden.session).await?.is_some());
    let other = garden.serve("main", &server.endpoint).await?;
    other.push().perform(&garden.session).await?;
    let names = "xyz.pets.pet/name";
    let late = garden.facts(&other, names).await?;
    let device = garden.serve("device", &server.endpoint).await?;
    assert_ne!(garden.facts(&device, names).await?, late);

    let opened = || reactor.repository("garden").branch("device");
    let unproven = garden.unproven().await?;
    let refused = opened().migrate_once(&unproven).await;
    assert!(
        matches!(refused, Err(ReactorError::Waits { refused: true, .. })),
        "{refused:?}"
    );
    assert_eq!(garden.branch("device").await?.revision(), Some(before));

    let state = opened().acquire(&garden.session).await?.state;
    state.retry_migration();
    opened().migrate_once(&garden.session).await?;
    let device = garden.branch("device").await?;
    assert!(!device.needs_migration(&garden.session).await?);
    assert_eq!(garden.facts(&device, names).await?, late);
    Ok(())
}

/// A later release has moved what the server holds: only an update of tonk
/// helps, so that is said, to everyone who asks, in place of a server to wait
/// for. Nothing is written, not even for a person who would go on without it.
#[tokio::test]
async fn it_asks_for_an_update_where_a_later_release_moved_its_server() -> Result<()> {
    let garden = Garden::open().await?;
    let before = garden.branch(BEFORE).await?.revision().context("a head")?;
    let device = garden.branch("device").await?;
    let reset = device.reset(before.clone());
    reset.perform(&garden.session).await?;

    // Another device moved it to this release, and a later one from there.
    let server = UcanServer::start(1 << 24).await?;
    let reactor = garden.reactor().await?;
    let other = reactor.repository("garden").branch("main");
    assert!(other.migrate_once(&garden.session).await?.is_some());
    let other = garden.serve("main", &server.endpoint).await?;
    other.push().perform(&garden.session).await?;
    let mut head = other.revision().context("a head")?;
    head.format = Fields::at_level(READS_UP_TO + 1);
    head.signature = Attest::new(head.payload()).perform(&garden.session).await?;
    let address = SiteAddress::Ucan(UcanAddress::new(&server.endpoint));
    let there = tonk_account::peer::connect(address, garden.peer.did(), &garden.session).await?;
    let there = there.branch("main").open().perform(&garden.session).await?;
    there.fetch().perform(&garden.session).await?;
    there.publish(head).perform(&garden.session).await?;
    garden.serve("device", &server.endpoint).await?;

    let opened = || reactor.repository("garden").branch("device");
    let (first, second) = (opened(), opened());
    let (one, two) = tokio::join!(
        first.migrate_once(&garden.session),
        second.migrate_once(&garden.session)
    );
    for refused in [one, two, {
        let state = opened().acquire(&garden.session).await?.state;
        state.retry_migration();
        opened().migrate_once(&garden.session).await
    }] {
        assert!(
            matches!(refused, Err(ReactorError::NewerFormat { .. })),
            "{refused:?}"
        );
    }
    let waiting = opened().acquire(&garden.session).await?.state.waiting();
    let waiting = waiting.context("it waits")?;
    assert!(matches!(waiting, Waiting::Update(_)), "{waiting:?}");
    assert!(!waiting.passes(), "trying again doesn't help");
    let saved = opened()
        .transaction()
        .assert(text("xyz.pets.pet/name", "id:late", "Late")?)
        .commit()
        .perform(&garden.session)
        .await;
    assert!(
        matches!(saved, Err(ReactorError::NewerFormat { .. })),
        "{:?}",
        saved.err()
    );
    assert_eq!(garden.branch("device").await?.revision(), Some(before));
    Ok(())
}

/// A device whose access was taken moves nothing by itself: what it has not
/// sent stays where it is, and is read from a branch of its own. That can't be
/// written to, is found again by another run, and goes nowhere. Once there is
/// access again the edit is moved and sent with the rest.
#[tokio::test]
async fn it_keeps_what_it_had_not_sent_until_it_has_access_again() -> Result<()> {
    let garden = Garden::open().await?;
    let server = UcanServer::start(1 << 24).await?;
    let gate = Gate::before(&server).await?;
    let other = garden.copy().await?;
    // The other device moved the space and sent it, with what it had.
    other.serve("main", &server.endpoint).await?;
    let theirs = other.reactor().await?;
    let theirs = theirs.repository("garden").branch("main");
    assert!(theirs.migrate_once(&other.session).await?.is_some());

    let main = garden.serve("main", &gate.endpoint).await?;
    write_earlier(&garden, &main, "Unsent").await?;
    let before = main.revision();
    let names = "xyz.pets.pet/name";
    let unsent = ("pet:Unsent".to_owned(), "Unsent".to_owned());
    gate.is(Gate::REVOKED);

    let reactor = garden.reactor().await?;
    let opened = || reactor.repository("garden").branch("main");
    let refused = opened().migrate_once(&garden.session).await;
    assert!(
        matches!(refused, Err(ReactorError::Waits { refused: true, .. })),
        "{refused:?}"
    );
    let aside = opened().read_aside(&garden.session).await?;
    let aside = aside.context("it is read from a branch of its own")?;
    let read = garden.branch(&aside).await?;
    assert!(!read.needs_migration(&garden.session).await?);
    assert!(tonk_account::peer::upstream(&read).is_none());
    assert!(garden.facts(&read, names).await?.contains(&unsent));
    let shown = read.revision();
    let written = reactor.repository("garden").branch(&aside).transaction();
    let written = written.assert(text(names, "pet:Lost", "Lost")?).commit();
    let written = written.perform(&garden.session).await;
    assert!(
        matches!(written, Err(ReactorError::ReadOnly)),
        "{:?}",
        written.err()
    );
    let again = garden.reactor().await?;
    let again = again.repository("garden").branch("main");
    let refused = again.migrate_once(&garden.session).await;
    assert!(matches!(refused, Err(ReactorError::Waits { .. })));
    assert_eq!(
        again.read_aside(&garden.session).await?,
        Some(aside.clone())
    );
    assert_eq!(garden.branch(&aside).await?.revision(), shown);
    assert_eq!(garden.branch("main").await?.revision(), before);

    gate.is(Gate::OPEN);
    opened()
        .acquire(&garden.session)
        .await?
        .state
        .retry_migration();
    assert!(opened().migrate_once(&garden.session).await?.is_some());
    assert_eq!(opened().read_aside(&garden.session).await?, None);
    // It is in what the server holds, for everyone.
    theirs
        .pull(Download::QueriedRanges)
        .perform(&other.session)
        .await?;
    let theirs = other.branch("main").await?;
    assert!(other.facts(&theirs, names).await?.contains(&unsent));
    Ok(())
}

/// One who may only read opens a space nobody has moved: the server gives
/// what it holds and takes nothing. They read it from a branch of its own, and
/// what a writer moved once that is there. (This release sends nothing the
/// earlier one wrote, so the server here holds nothing before the writer does.)
#[tokio::test]
async fn it_shows_a_reader_what_a_writer_has_still_to_move() -> Result<()> {
    let garden = Garden::open().await?;
    let server = UcanServer::start(1 << 24).await?;
    let gate = Gate::before(&server).await?;
    let writer = garden.copy().await?;
    writer.serve("main", &server.endpoint).await?;
    garden.serve("main", &gate.endpoint).await?;

    let refuses = gate.clone();
    let meanwhile = Meanwhile::new(async move { refuses.is(Gate::REVOKED) });
    let reactor = garden.reactor_with(meanwhile).await?;
    let opened = || reactor.repository("garden").branch("main");
    let refused = opened().migrate_once(&garden.session).await;
    assert!(
        matches!(refused, Err(ReactorError::Waits { refused: true, .. })),
        "{refused:?}"
    );
    gate.is(Gate::OPEN);
    let aside = opened().read_aside(&garden.session).await?;
    let read = garden.branch(&aside.context("a branch to read")?).await?;
    let names = "xyz.pets.pet/name";
    let main = garden.branch("main").await?;
    assert_eq!(
        garden.facts(&read, names).await?,
        garden.facts(&main, names).await?
    );

    let writes = writer.reactor().await?;
    let writes = writes.repository("garden").branch("main");
    assert!(writes.migrate_once(&writer.session).await?.is_some());
    opened()
        .acquire(&garden.session)
        .await?
        .state
        .retry_migration();
    opened().migrate_once(&garden.session).await?;
    let (mine, theirs) = (garden.branch("main").await?, writer.branch("main").await?);
    assert_eq!(mine.revision(), theirs.revision());
    assert_eq!(opened().read_aside(&garden.session).await?, None);
    Ok(())
}

/// A tree laid out before dialog 0.3 is written anew as a whole, so a device
/// that holds what it read of one and no more, and is refused the rest, can't
/// be shown it by this release. It is told so, and the space stays as it was.
#[tokio::test]
async fn it_leaves_a_space_that_is_here_in_part_as_it_is() -> Result<()> {
    let garden = Garden::open().await?;
    let server = UcanServer::start(1 << 24).await?;
    let gate = Gate::before(&server).await?;
    gate.is(Gate::REVOKED);
    let main = garden.serve("main", &gate.endpoint).await?;
    write_many(&garden, &main).await?;
    let names = "xyz.pets.pet/name";
    let pets = garden.facts(&main, names).await?;

    // The device looked at its pets, and never at what else there is: of
    // that it holds what reading the pets fetched beside them.
    let mut away = BTreeMap::new();
    for (path, held) in garden.stored()? {
        if held.windows(15).any(|held| held == b"said said said ") {
            fs::remove_file(&path)?;
            away.insert(path, held);
        }
    }
    let all = away.len();
    let (garden, main) = loop {
        let garden = Garden::opened(garden.root.clone()).await?;
        let main = garden.branch("main").await?;
        let missing = match garden.facts(&main, names).await {
            Ok(read) => {
                assert_eq!(read, pets);
                break (garden, main);
            }
            Err(error) => error.to_string(),
        };
        let looked_at = away.keys().find(|path| {
            path.rsplit('/')
                .next()
                .is_some_and(|name| missing.contains(name))
        });
        let looked_at = looked_at.cloned().context(missing)?;
        fs::write(&looked_at, &away[&looked_at])?;
        away.remove(&looked_at);
    };
    assert!(
        away.len() > 10 && away.len() * 10 > all * 9,
        "{} of {all}",
        away.len()
    );
    let elsewhere = garden.facts(&main, "xyz.other.thing/text").await;
    assert!(elsewhere.is_err(), "the rest is not here");

    let reactor = garden.reactor().await?;
    let opened = reactor.repository("garden").branch("main");
    let refused = opened.migrate_once(&garden.session).await;
    assert!(matches!(
        refused,
        Err(ReactorError::Waits { refused: true, .. })
    ));
    for _ in 0..2 {
        let aside = opened.read_aside(&garden.session).await;
        assert!(
            matches!(
                aside,
                Err(ReactorError::Upgrade { .. } | ReactorError::Commit(_))
            ),
            "{aside:?}"
        );
    }
    let still = garden.branch("main").await?;
    assert_eq!(still.revision(), main.revision());
    assert_eq!(garden.facts(&still, names).await?, pets);
    Ok(())
}

/// A device that holds what it read of a space of the earlier release, and no
/// more, fetches the rest while its server is in reach. So the space can be
/// shown where it is opened first once that is gone. Until then nothing is
/// moved, and the reactor holds nothing open.
#[tokio::test]
async fn it_fetches_what_it_shows_once_its_server_is_gone() -> Result<()> {
    let garden = Garden::open().await?;
    let server = UcanServer::start(1 << 24).await?;
    let gate = Gate::before(&server).await?;
    let main = garden.serve("main", &gate.endpoint).await?;
    write_many(&garden, &main).await?;
    let head = main.revision();
    let things = "xyz.other.thing/text";
    let all = garden.facts(&main, things).await?;
    assert_eq!(all.len(), 20_000);
    // The server holds them. They are put there by hand, as this release sends
    // nothing that the earlier one wrote.
    let archive = Subject::from(garden.peer.did()).writer().archive();
    let index = archive.catalog("index");
    // The root of the tree stays here, as any read of the branch brings it.
    let root = *head.as_ref().context("a head")?.tree.hash();
    for (path, held) in garden.stored()? {
        let is_root = blake3::hash(&held).as_bytes() == &root;
        if !is_root && held.windows(15).any(|held| held == b"said said said ") {
            fs::remove_file(&path)?;
            index.clone().put(held).perform(&server.store).await?;
        }
    }

    // As each start of the worker finds it.
    let start = || async {
        let garden = Garden::opened(garden.root.clone()).await?;
        let reactor = garden.reactor().await?;
        anyhow::Ok((garden, reactor))
    };
    gate.is(Gate::CLOSED);
    let (here, reactor) = start().await?;
    let opened = reactor.repository("garden").branch("main");
    let refused = opened.migrate_once(&here.session).await;
    assert!(
        matches!(refused, Err(ReactorError::Waits { refused: false, .. })),
        "{refused:?}"
    );
    let aside = opened.read_aside(&here.session).await;
    assert!(
        matches!(
            aside,
            Err(ReactorError::Upgrade { .. }
                | ReactorError::Commit(_)
                | ReactorError::Waits { refused: false, .. })
        ),
        "{aside:?}"
    );
    let unfetched = reactor.repository("moved").branch("main");
    assert!(unfetched.fetch_unmoved(&here.session).await.is_err());

    gate.is(Gate::OPEN);
    let (here, reactor) = start().await?;
    let unmoved = reactor.repository("moved").branch("main");
    assert!(unmoved.fetch_unmoved(&here.session).await?);
    assert!(!reactor.repos().read().contains_key("moved"));
    let still = here.branch("main").await?;
    assert_eq!(still.revision(), head);
    assert!(still.needs_migration(&here.session).await?);

    gate.is(Gate::CLOSED);
    let (here, reactor) = start().await?;
    let opened = reactor.repository("garden").branch("main");
    assert!(opened.migrate_once(&here.session).await.is_err());
    let aside = opened.read_aside(&here.session).await?;
    let aside = aside.context("it is read from a branch of its own")?;
    let read = here.branch(&aside).await?;
    assert_eq!(here.facts(&read, things).await?, all);

    // What is moved is not fetched.
    gate.is(Gate::OPEN);
    let (here, reactor) = start().await?;
    let opened = reactor.repository("garden").branch("main");
    assert!(opened.migrate_once(&here.session).await?.is_some());
    let moved = reactor.repository("moved").branch("main");
    assert!(!moved.fetch_unmoved(&here.session).await?);
    Ok(())
}

/// A device that knows a space and holds nothing of it, not even what says that
/// it has to be moved, waits for its server as one that holds a part does. It
/// fails with no error of its own.
#[tokio::test]
async fn it_waits_for_a_server_that_holds_even_what_says_it_has_to_move() -> Result<()> {
    let garden = Garden::open().await?;
    let server = UcanServer::start(1 << 24).await?;
    let gate = Gate::before(&server).await?;
    let main = garden.serve("main", &gate.endpoint).await?;
    let head = main.revision().context("a head")?;
    let archive = Subject::from(garden.peer.did()).writer().archive();
    let index = archive.catalog("index");
    let root = *head.tree.hash();
    let mut taken = 0;
    for (path, held) in garden.stored()? {
        if blake3::hash(&held).as_bytes() == &root {
            fs::remove_file(&path)?;
            index.clone().put(held).perform(&server.store).await?;
            taken += 1;
        }
    }
    assert_eq!(taken, 1, "the root of the tree is a block of its own");

    gate.is(Gate::CLOSED);
    let here = Garden::opened(garden.root.clone()).await?;
    let reactor = here.reactor().await?;
    let opened = reactor.repository("garden").branch("main");
    for _ in 0..2 {
        let refused = opened.migrate_once(&here.session).await;
        assert!(
            matches!(refused, Err(ReactorError::Waits { refused: false, .. })),
            "{refused:?}"
        );
    }
    gate.is(Gate::OPEN);
    assert!(opened.migrate_once(&here.session).await?.is_some());
    Ok(())
}

/// The branches of `garden` that keep what it was, with the facts of `the` in
/// each.
async fn kept(garden: &Garden, the: &str) -> Result<BTreeMap<String, BTreeSet<(String, String)>>> {
    let env = &garden.session;
    let registry = Subject::from(garden.space().await?.did()).registry();
    let registry = registry.open().perform(env).await?;
    let operator = Identify.perform(env).await?;
    let mut kept = BTreeMap::new();
    for branch in registry::list(&registry, &operator, env).await? {
        if is_kept(&branch.name.0) {
            let before = garden.branch(&branch.name.0).await?;
            assert!(before.needs_migration(env).await?, "it is as it was");
            kept.insert(branch.name.0, garden.facts(&before, the).await?);
        }
    }
    Ok(kept)
}

/// A move leaves the branch as it was under a name of its own, which nothing
/// moves or writes to after.
#[tokio::test]
async fn it_keeps_a_branch_of_what_it_was_before_the_move() -> Result<()> {
    let names = "xyz.pets.pet/name";
    let garden = Garden::open().await?;
    let main = garden.branch("main").await?;
    let head = main.revision();
    let pets = garden.facts(&main, names).await?;
    assert!(kept(&garden, names).await?.is_empty());

    let reactor = garden.reactor().await?;
    let opened = |name: &'static str| reactor.repository("garden").branch(name);
    assert!(
        opened("main")
            .migrate_once(&garden.session)
            .await?
            .is_some()
    );
    let before = kept(&garden, names).await?;
    assert_eq!(before.values().collect::<Vec<_>>(), [&pets]);
    let name: &'static str = before.into_keys().next().context("one")?.leak();
    assert!(name.starts_with("main-before-0.6-"), "{name}");
    assert_eq!(garden.branch(name).await?.revision(), head);

    // The list of the branches is kept as the earlier release reads it, with
    // that one in it. Without it, it opens none of them.
    let space = garden.space().await?.did();
    let cells = Subject::from(space).reader().memory();
    let cells = cells
        .space("branch")
        .list()
        .perform(&garden.session)
        .await?;
    let mut lists = Vec::new();
    for cell in cells
        .iter()
        .filter_map(|cell| cell.strip_suffix("/revision"))
    {
        if cell.starts_with("meta-before-0.6-") {
            lists.extend(garden.branch(cell).await?.revision());
        }
    }
    lists.sort_by_key(|head| head.edition);
    let list = lists.last().context("a list")?;
    assert!(matches!(list.format.level(), Ok(0)));
    assert_eq!(garden.branch("meta").await?.revision().as_ref(), Some(list));

    let moved = opened(name).migrate_once(&garden.session).await;
    assert!(matches!(moved, Err(ReactorError::Kept { .. })), "{moved:?}");
    let before = garden.branch(name).await?;
    let moved = dialog_reactor::migrate(&before, &Converting(Bundled), &garden.session).await;
    assert!(matches!(moved, Err(ReactorError::Kept { .. })), "{moved:?}");
    let written = opened(name).may_write();
    assert!(matches!(written, Err(ReactorError::Kept { .. })));
    assert_eq!(garden.branch(name).await?.revision(), head);

    // Nor is one made of a space that has been moved.
    let again = garden.reactor().await?;
    let again = again.repository("garden").branch("main");
    again.migrate_once(&garden.session).await?;
    assert_eq!(kept(&garden, names).await?.len(), 1);
    Ok(())
}

/// Two devices of the earlier release that each wrote what the other lacks:
/// the server keeps its own head, and each device the one it had.
#[tokio::test]
async fn it_keeps_what_each_device_had_before_the_move() -> Result<()> {
    let names = "xyz.pets.pet/name";
    let one = Garden::open().await?;
    let sent = one.branch(BEFORE).await?.revision().context("a head")?;
    let two = one.copy().await?;
    let own = two.branch("main").await?;
    write_earlier(&two, &own, "OnlyHere").await?;

    // The server as the earlier release left it. It is put there by hand, as
    // this one sends nothing that the earlier one wrote.
    let server = UcanServer::start(1 << 24).await?;
    let index = Subject::from(one.peer.did()).writer().archive();
    let index = index.catalog("index");
    for (_, held) in one.stored()? {
        index.clone().put(held).perform(&server.store).await?;
    }
    for garden in [&one, &two] {
        garden.serve("main", &server.endpoint).await?;
    }
    let there = one.served_at(one.peer.did(), &server.endpoint).await?;
    let connection = there.repository().connection(&one.session);
    let put = there.upstream().publish(sent.clone());
    put.perform(&connection).await?;

    let mut had = Vec::new();
    for garden in [&one, &two] {
        let main = garden.branch("main").await?;
        let (head, pets) = (main.revision(), garden.facts(&main, names).await?);
        let reactor = garden.reactor().await?;
        let opened = reactor.repository("garden").branch("main");
        opened.migrate_once(&garden.session).await?;
        let before = kept(garden, names).await?;
        assert!(before.values().any(|kept| *kept == pets), "{before:?}");
        let mut is_there = false;
        for name in before.keys() {
            is_there |= garden.branch(name).await?.revision() == head;
        }
        assert!(is_there, "its head is kept as it was");
        had.extend(pets);
    }
    let main = two.branch("main").await?;
    let now = two.facts(&main, names).await?;
    assert!(had.iter().all(|pet| now.contains(pet)), "{now:?}");

    // One for both devices, and as it was.
    let replica = there.repository();
    assert_eq!(server.store.cells(), 2, "main, and what it was");
    for garden in [&one, &two] {
        let mut followed = BTreeSet::new();
        for name in kept(garden, names).await?.keys() {
            for upstream in garden.branch(name).await?.pulls().iter() {
                let Upstream::Remote { branch, .. } = upstream else {
                    continue;
                };
                followed.insert(branch.clone());
            }
        }
        let followed: Vec<_> = followed.iter().map(String::as_str).collect();
        assert_eq!(followed, ["main-before-0.6"]);
    }
    let followed = replica.branch("main-before-0.6").open();
    let followed = followed.perform(&one.session).await?;
    let head = followed.fetch().perform(&one.session).await?;
    assert_eq!(head, Some(sent));
    Ok(())
}

/// The branch on the server that holds what a space was can hold another head
/// already: a device that went back wrote to it, or one of the earlier release
/// sent more since. No head there is dropped for another.
#[tokio::test]
async fn it_drops_nothing_that_was_kept_at_its_server() -> Result<()> {
    let one = Garden::open().await?;
    let less = one.branch(BEFORE).await?.revision().context("a head")?;
    let two = one.copy().await?;
    let own = two.branch("main").await?;
    write_earlier(&two, &own, "OnlyHere").await?;
    let more = two.branch("main").await?.revision().context("a head")?;
    assert!(less.edition < more.edition);

    for (held, head) in [(&less, &more), (&more, &less)] {
        let garden = one.copy().await?;
        let server = UcanServer::start(1 << 24).await?;
        let index = Subject::from(one.peer.did()).writer().archive();
        let index = index.catalog("index");
        for (_, held) in one.stored()?.into_iter().chain(two.stored()?) {
            index.clone().put(held).perform(&server.store).await?;
        }
        garden.serve("main", &server.endpoint).await?;
        let there = garden
            .served_at(garden.peer.did(), &server.endpoint)
            .await?;
        let replica = there.repository();
        let connection = replica.connection(&garden.session);
        let before = replica.branch("main-before-0.6").open();
        let before = before.perform(&garden.session).await?;
        for (branch, head) in [(&there, head), (&before, held)] {
            let put = branch.upstream().publish(head.clone());
            put.perform(&connection).await?;
        }

        let reactor = garden.reactor().await?;
        let opened = reactor.repository("garden").branch("main");
        opened.migrate_once(&garden.session).await?;

        // `main`, the one it follows with the later head, and the other.
        assert_eq!(server.store.cells(), 3);
        let now = before.fetch().perform(&garden.session).await?;
        assert_eq!(now.as_ref(), Some(&more));
        let other = blake3::hash(format!("{less:?}").as_bytes()).to_hex();
        let other = format!("main-before-0.6-{}", &other[..16]);
        let other = replica.branch(other).open();
        let other = other.perform(&garden.session).await?;
        let other = other.fetch().perform(&garden.session).await?;
        assert_eq!(other.as_ref(), Some(&less));
    }
    Ok(())
}

/// What a person wrote on the earlier release and had not sent waits with the
/// space while its server is away, and is there once it was moved, for the
/// others too, beside what another device moved and sent meanwhile.
#[tokio::test]
async fn it_keeps_what_was_not_sent_before_the_update() -> Result<()> {
    let names = "xyz.pets.pet/name";
    let garden = Garden::open().await?;
    // The released tonk wrote the last pet, which no other device has.
    let written = garden.branch("main").await?;
    let head = written.revision();
    let before = garden.branch(BEFORE).await?;
    let sent = garden.facts(&before, names).await?;
    let unsent = garden.facts(&written, names).await?;
    let unsent: BTreeSet<_> = unsent.difference(&sent).cloned().collect();
    assert_eq!(unsent.len(), 1, "{unsent:?}");

    let server = UcanServer::start(1 << 24).await?;
    let reactor = garden.reactor().await?;
    let opened = |name: &'static str| reactor.repository("garden").branch(name);
    let reset = before.revision().context("a head")?;
    let other = garden.branch("other").await?;
    other.reset(reset).perform(&garden.session).await?;
    opened("other").migrate_once(&garden.session).await?;
    let other = garden.serve("other", &server.endpoint).await?;
    other.push().perform(&garden.session).await?;

    let nowhere = "http://127.0.0.1:9";
    garden.serve("main", nowhere).await?;
    let away = opened("main").migrate_once(&garden.session).await;
    assert!(
        matches!(away, Err(ReactorError::Waits { refused: false, .. })),
        "{away:?}"
    );
    assert_eq!(garden.branch("main").await?.revision(), head);

    garden
        .serve_instead("main", nowhere, &server.endpoint)
        .await?;
    let again = garden.reactor().await?;
    let again = again.repository("garden").branch("main");
    again.migrate_once(&garden.session).await?;
    let main = garden.branch("main").await?;
    assert!(!main.needs_migration(&garden.session).await?);
    assert!(garden.facts(&main, names).await?.is_superset(&unsent));
    main.push().perform(&garden.session).await?;
    other
        .pull(Download::Everything)
        .perform(&garden.session)
        .await?;
    let everywhere = garden.facts(&other, names).await?;
    assert!(everywhere.is_superset(&unsent), "{everywhere:?}");
    assert!(everywhere.is_superset(&sent), "{everywhere:?}");
    Ok(())
}

/// An account confirmed right after its server said that it wasn't: the
/// branch has moved by itself, and another device may have sent a head of its
/// own by then. The first push does not write over it. It is taken in by a
/// pull, and both have everything.
#[tokio::test]
async fn it_joins_what_was_sent_once_its_account_was_activated() -> Result<()> {
    let names = "xyz.pets.pet/name";
    let garden = Garden::open().await?;
    let reason = AuthorizeError::Declined {
        recourse: Recourse::Retry,
        reason: "the subject's own registration awaits email activation".to_owned(),
    };
    let refuses = refusing(&reason).await?;
    garden.serve("main", &refuses).await?;
    let reactor = garden.reactor().await?;
    let moved = reactor.repository("garden").branch("main");
    assert!(moved.migrate_once(&garden.session).await?.is_some());

    let server = UcanServer::start(1 << 24).await?;
    let opened = || reactor.repository("garden").branch("other");
    let before = garden.branch(BEFORE).await?.revision().context("a head")?;
    let other = garden.branch("other").await?;
    other.reset(before).perform(&garden.session).await?;
    let saved = opened()
        .transaction()
        .assert(text(names, "id:second", "Second")?);
    saved.commit().perform(&garden.session).await?;
    let other = garden.serve("other", &server.endpoint).await?;
    other.push().perform(&garden.session).await?;
    let theirs = garden.facts(&other, names).await?;

    let main = garden
        .serve_instead("main", &refuses, &server.endpoint)
        .await?;
    let own = garden.facts(&main, names).await?;
    let pushed = main.push().perform(&garden.session).await;
    assert!(
        matches!(pushed, Err(PushError::NonFastForward { .. })),
        "{pushed:?}"
    );
    other
        .pull(Download::Everything)
        .perform(&garden.session)
        .await?;
    assert_eq!(
        garden.facts(&other, names).await?,
        theirs,
        "not written over"
    );

    main.pull(Download::Everything)
        .perform(&garden.session)
        .await?;
    main.push().perform(&garden.session).await?;
    other
        .pull(Download::Everything)
        .perform(&garden.session)
        .await?;
    let all: BTreeSet<_> = own.union(&theirs).cloned().collect();
    assert_eq!(garden.facts(&main, names).await?, all);
    assert_eq!(garden.facts(&other, names).await?, all);
    Ok(())
}

/// An account whose email was never confirmed has no server to wait for: that
/// took nothing of it, and the email is confirmed from inside tonk. A refusal that
/// passes for another reason is waited for.
#[tokio::test]
async fn it_moves_by_itself_while_its_account_awaits_activation() -> Result<()> {
    let refused = |who: &str| AuthorizeError::Declined {
        recourse: Recourse::Retry,
        reason: who.to_owned(),
    };
    for who in [
        "the subject's own registration",
        "the provider of did:key:z",
    ] {
        let garden = Garden::open().await?;
        let reason = refused(&format!("{who} awaits email activation"));
        assert!(garden.refused_with(&reason).await?.is_some(), "{who}");
    }
    let garden = Garden::open().await?;
    let before = garden.branch("main").await?.revision();
    let reason = refused("the subscription for did:key:z is suspended: a bill");
    let waits = garden.refused_with(&reason).await;
    assert!(
        matches!(waits, Err(ReactorError::Waits { refused: true, .. })),
        "{waits:?}"
    );
    assert_eq!(garden.branch("main").await?.revision(), before);
    Ok(())
}

/// Write so much beside the pets that a device which reads those has no need
/// of most of it.
async fn write_many(garden: &Garden, branch: &Branch) -> Result<()> {
    let env = &garden.session;
    branch.migrate().alone().perform(env).await?;
    let mut write = branch.transaction();
    for at in 0..20_000 {
        let said = format!("{at} {}", "said ".repeat(20));
        write = write.assert(text("xyz.other.thing/text", &format!("thing:{at}"), &said)?);
    }
    let write = write.commit().perform(env).await?;
    write.publish().perform(env).await?;
    branch.rekey_storage(0).perform(env).await?;
    let mut head = branch.revision().context("a head")?;
    head.format = Fields::at_level(0);
    head.signature = Attest::new(head.payload()).perform(env).await?;
    branch.reset(head).perform(env).await?;
    assert!(branch.needs_migration(env).await?);
    Ok(())
}

/// The libraries of a program that can ask its person.
struct Asking;

#[async_trait::async_trait]
impl Libraries for Asking {
    async fn text(&self, source: &str) -> Result<String, String> {
        Converting(Bundled).text(source).await
    }

    fn converts(&self, asked: &Asked) -> bool {
        Converting(Bundled).converts(asked)
    }

    fn asks_before_sending(&self) -> bool {
        true
    }
}

/// A space its person paused sends nothing before they said so, and is read
/// meanwhile. Then it is moved and sent, and stays paused.
#[tokio::test]
async fn it_asks_before_a_paused_space_is_sent() -> Result<()> {
    let garden = Garden::open().await?;
    let server = UcanServer::start(1 << 24).await?;
    let main = garden.serve("main", &server.endpoint).await?;
    let env = &garden.session;
    let replica = tonk_schema::Replica::new(garden.peer.did(), main.of().clone());
    main.migrate().alone().perform(env).await?;
    let paused = Fact {
        the: "xyz.tonk.sync/enabled".parse()?,
        of: replica.this().clone(),
        is: Value::Boolean(false),
    };
    let write = main.transaction().assert(Raw(paused)).commit();
    write.perform(env).await?.publish().perform(env).await?;
    write_earlier(&garden, &main, "Unsent").await?;
    let before = main.revision();

    let reactor = garden.reactor_with(Arc::new(Asking)).await?;
    let opened = || reactor.repository("garden").branch("main");
    let refused = opened().migrate_once(env).await;
    assert!(matches!(refused, Err(ReactorError::Paused)), "{refused:?}");
    let state = opened().acquire(env).await?.state;
    assert_eq!(state.waiting(), Some(Waiting::Paused));
    let aside = opened()
        .read_aside(env)
        .await?
        .context("a branch to read")?;
    let read = garden.branch(&aside).await?;
    assert!(!garden.facts(&read, "xyz.pets.pet/name").await?.is_empty());
    assert_eq!(garden.branch("main").await?.revision(), before);
    let other = garden.serve("other", &server.endpoint).await?;
    other.pull(Download::MinimalRanges).perform(env).await?;
    assert!(other.revision().is_none(), "nothing was sent");

    state.send_paused();
    assert!(opened().migrate_once(env).await?.is_some());
    other.pull(Download::MinimalRanges).perform(env).await?;
    let main = garden.branch("main").await?;
    assert_eq!(other.revision(), main.revision());
    let still = garden.facts(&main, "xyz.tonk.sync/enabled").await?;
    assert!(
        still.iter().any(|(_, is)| is == "Boolean(false)"),
        "{still:?}"
    );
    Ok(())
}

/// The libraries of a program whose person asks for the move just after it was
/// refused for the first time.
#[derive(Default)]
struct AskedMeanwhile(std::sync::atomic::AtomicBool);

#[async_trait::async_trait]
impl Libraries for AskedMeanwhile {
    async fn text(&self, source: &str) -> Result<String, String> {
        Bundled.text(source).await
    }

    fn converts(&self, _: &Asked) -> bool {
        self.0.swap(true, std::sync::atomic::Ordering::AcqRel)
    }
}

/// Who asks for the move while a try that was refused is still ending has it
/// made, and isn't told what that try met. Which of the two gets there first is
/// not settled here, and the one that does is refused.
#[tokio::test]
async fn it_moves_for_who_asks_while_a_refused_try_ends() -> Result<()> {
    let garden = Garden::open().await?;
    let reactor = garden.reactor_with(Arc::new(AskedMeanwhile::default()));
    let reactor = reactor.await?;
    let opened = || reactor.repository("garden").branch("main");
    let (one, other) = (opened(), opened());
    let tries = tokio::join!(
        one.migrate_once(&garden.session),
        other.migrate_once(&garden.session)
    );
    assert!(
        matches!(
            tries,
            (Err(ReactorError::Held { .. }), Ok(Some(_)))
                | (Ok(Some(_)), Err(ReactorError::Held { .. }))
        ),
        "{tries:?}"
    );
    assert!(!opened().migration_pending(&garden.session).await?);
    Ok(())
}

/// A program that was not told to moves nothing, whatever it opens: it
/// answers why before it asks a server, and the space stays byte for byte.
#[tokio::test]
async fn it_moves_nothing_it_was_not_asked_to() -> Result<()> {
    let garden = Garden::open().await?;
    let space = || -> Result<BTreeMap<String, Vec<u8>>> {
        let mut stored = garden.stored()?;
        stored.retain(|path, _| path.contains("/moved/"));
        Ok(stored)
    };
    let stored = space()?;
    let reactor = garden.reactor().await?.with_libraries(Arc::new(Bundled));
    let opened = || reactor.repository("garden").branch("main");
    let refused = opened().migrate_once(&garden.session).await;
    assert!(
        matches!(refused, Err(ReactorError::Held { .. })),
        "{refused:?}"
    );
    // Two who ask at once are both told, and neither that nothing has to move.
    let reactor = garden.reactor().await?.with_libraries(Arc::new(Bundled));
    let opened = || reactor.repository("garden").branch("main");
    let (first, second) = (opened(), opened());
    let (one, two) = tokio::join!(
        first.migrate_once(&garden.session),
        second.migrate_once(&garden.session)
    );
    assert!(
        matches!(
            (&one, &two),
            (
                Err(ReactorError::Held { .. }),
                Err(ReactorError::Held { .. })
            )
        ),
        "{one:?} {two:?}"
    );
    // Whoever opens it next is told of it too.
    assert!(opened().migration_pending(&garden.session).await?);
    let branch = garden.branch("main").await?;
    let written = dialog_reactor::migrate(&branch, &Bundled, &garden.session).await;
    assert!(
        matches!(written, Err(ReactorError::Held { .. })),
        "{written:?}"
    );
    let saved = opened()
        .transaction()
        .assert(text("xyz.pets.pet/name", "id:late", "Late")?)
        .commit()
        .perform(&garden.session)
        .await;
    assert!(
        matches!(saved, Err(ReactorError::Held { .. })),
        "{:?}",
        saved.err()
    );
    assert!(!stored.is_empty() && space()? == stored);
    Ok(())
}

/// An account of the earlier release holds nothing that says of which release
/// it is. A program that converts nothing leaves it byte for byte, and one
/// that converts moves it: other devices of that release keep it meanwhile.
#[tokio::test]
async fn it_leaves_an_account_that_nobody_asked_to_move() -> Result<()> {
    let garden = Garden::of(ACCOUNT).await?;
    let env = &garden.session;
    let space = || -> Result<BTreeMap<String, Vec<u8>>> {
        let mut stored = garden.stored()?;
        stored.retain(|path, _| path.contains("/moved/"));
        Ok(stored)
    };
    let main = garden.branch("main").await?;
    let head = main.revision().context("a head")?;
    assert!(garden.facts(&main, CONCEPT).await?.is_empty());
    let stored = space()?;
    for _ in 0..2 {
        let reactor = garden.reactor().await?.with_libraries(Arc::new(Bundled));
        let opened = || reactor.repository("garden").branch("main");
        assert!(opened().migration_pending(env).await?);
        let refused = opened().migrate_once(env).await;
        assert!(
            matches!(refused, Err(ReactorError::Held { .. })),
            "{refused:?}"
        );
        let save = opened().transaction();
        let save = save.assert(text("xyz.pets.pet/name", "pet:after", "Rex")?);
        let saved = save.commit().perform(env).await;
        assert!(
            matches!(saved, Err(ReactorError::Held { .. })),
            "{:?}",
            saved.err()
        );
    }
    let left = garden.branch("main").await?;
    assert_eq!(left.revision(), Some(head));
    assert!(!stored.is_empty() && space()? == stored);

    let server = UcanServer::start(1 << 24).await?;
    garden.serve("main", &server.endpoint).await?;
    let reactor = garden.reactor().await?;
    let opened = || reactor.repository("garden").branch("main");
    assert!(opened().migrate_once(env).await?.is_some());
    assert!(!opened().migration_pending(env).await?);
    Ok(())
}

/// Write the pet `name` to `branch` as a device on the earlier release does:
/// in its layout, under a head minted in its format.
async fn write_earlier(garden: &Garden, branch: &Branch, name: &str) -> Result<()> {
    let pet = text("xyz.pets.pet/name", &format!("pet:{name}"), name)?;
    write_all_earlier(garden, branch, [pet]).await
}

/// Write `facts` to `branch` as [`write_earlier`] writes a pet.
async fn write_all_earlier(
    garden: &Garden,
    branch: &Branch,
    facts: impl IntoIterator<Item = Raw>,
) -> Result<()> {
    let env = &garden.session;
    branch.migrate().alone().perform(env).await?;
    let mut write = branch.transaction();
    for fact in facts {
        write = write.assert(fact);
    }
    write
        .commit()
        .perform(env)
        .await?
        .publish()
        .perform(env)
        .await?;
    branch.rekey_storage(0).perform(env).await?;
    let mut head = branch.revision().context("a head")?;
    head.format = Fields::at_level(0);
    head.signature = Attest::new(head.payload()).perform(env).await?;
    branch.reset(head).perform(env).await?;
    assert!(branch.needs_migration(env).await?);
    Ok(())
}

/// Two devices of the earlier release wrote apart. Whoever opens and syncs
/// one of them unasked merges nothing and pushes nothing: the merge would be
/// in this release's format, and shut the other device out.
#[tokio::test]
async fn it_syncs_nothing_that_waits_for_its_person() -> Result<()> {
    let garden = Garden::open().await?;
    let env = &garden.session;
    let far = garden.branch("far").await?;
    let main = garden.branch("main").await?;
    far.reset(main.revision().context("a head")?)
        .perform(env)
        .await?;
    write_earlier(&garden, &far, "Far").await?;
    write_earlier(&garden, &main, "Near").await?;
    main.set_upstream(&far).perform(env).await?;
    let heads = async || -> Result<_> {
        let far = garden.branch("far").await?.revision();
        Ok((garden.branch("main").await?.revision(), far))
    };
    let before = heads().await?;

    let reactor = garden.reactor().await?.with_libraries(Arc::new(Bundled));
    let opened = || reactor.repository("garden").branch("main");
    let pulled = opened().pull(Download::MinimalRanges).perform(env).await;
    assert!(
        matches!(pulled, Err(ReactorError::Held { .. })),
        "{pulled:?}"
    );
    let pushed = opened().push().perform(env).await;
    assert!(
        matches!(pushed, Err(ReactorError::Held { .. })),
        "{pushed:?}"
    );
    assert_eq!(heads().await?, before);

    // What the rule keeps from happening: the merged head is of no format
    // that the other device reads.
    let main = garden.branch("main").await?;
    main.pull(Download::MinimalRanges).perform(env).await?;
    let merged = main.revision().context("a head")?;
    assert_ne!(merged.format, Fields::at_level(0));
    Ok(())
}

/// A device of the earlier release goes on writing to a space nobody asked to
/// have moved. Who opened it here, and may only read it perhaps, is shown that,
/// also where this device wrote what it has not sent: it is brought to the one
/// branch the space is read from. The space stays as it was, and its pull is
/// refused.
#[tokio::test]
async fn it_follows_a_space_that_waits_for_its_person() -> Result<()> {
    let names = "xyz.pets.pet/name";
    let garden = Garden::open().await?;
    let env = &garden.session;
    let far = garden.branch("far").await?;
    let main = garden.branch("main").await?;
    let head = main.revision().context("a head")?;
    far.reset(head).perform(env).await?;
    main.set_upstream(&far).perform(env).await?;
    write_earlier(&garden, &far, "Far").await?;
    write_earlier(&garden, &main, "Near").await?;
    let stood = garden.branch("main").await?.revision();

    let reactor = garden.reactor_with(Arc::new(Unasked)).await?;
    let opened = || reactor.repository("garden").branch("main");
    let held = opened().migrate_once(env).await;
    assert!(matches!(held, Err(ReactorError::Held { .. })), "{held:?}");
    // The background sync may pull before anyone reads it.
    let early = opened().pull(Download::MinimalRanges).perform(env).await;
    assert!(matches!(early, Err(ReactorError::Held { .. })), "{early:?}");
    let first = opened().read_aside(env).await?.context("it can be read")?;
    let lacks = async |wanted: &[&str]| -> Result<Vec<String>> {
        let pets = garden.facts(&garden.branch(&first).await?, names).await?;
        let lacks = |name: &&&str| !pets.iter().any(|(_, pet)| pet == **name);
        Ok(wanted
            .iter()
            .filter(lacks)
            .map(|name| name.to_string())
            .collect())
    };
    assert!(lacks(&["Far", "Near"]).await?.is_empty());

    for wrote in ["Farther", "Farthest"] {
        write_earlier(&garden, &garden.branch("far").await?, wrote).await?;
        let pulled = opened().pull(Download::MinimalRanges).perform(env).await;
        assert!(
            matches!(pulled, Err(ReactorError::Held { .. })),
            "{pulled:?}"
        );
        let lacks = lacks(&["Far", "Near", wrote]).await?;
        assert!(lacks.is_empty(), "{lacks:?}");
        let again = opened().read_aside(env).await?;
        assert_eq!(again.as_ref(), Some(&first), "one branch serves");
    }
    assert_eq!(garden.branch("main").await?.revision(), stood);

    // What was written while no tonk ran is there for the next.
    write_earlier(&garden, &garden.branch("far").await?, "Away").await?;
    let reactor = garden.reactor_with(Arc::new(Unasked)).await?;
    let opened = || reactor.repository("garden").branch("main");
    assert!(opened().migrate_once(env).await.is_err());
    assert_eq!(opened().read_aside(env).await?.as_ref(), Some(&first));
    assert!(
        lacks(&["Far", "Near", "Farthest", "Away"])
            .await?
            .is_empty()
    );

    // Tonk ended between taking it in and converting it.
    write_earlier(&garden, &garden.branch("far").await?, "Halfway").await?;
    let far = garden.branch("far").await?;
    let halfway = garden.branch(&first).await?;
    let pull = halfway.pull(Download::MinimalRanges).from(&far);
    pull.perform(env).await?;
    assert!(halfway.needs_migration(env).await?, "it can't be read so");
    let reactor = garden.reactor_with(Arc::new(Unasked)).await?;
    let opened = || reactor.repository("garden").branch("main");
    assert!(opened().migrate_once(env).await.is_err());
    assert_eq!(opened().read_aside(env).await?.as_ref(), Some(&first));
    assert!(!garden.branch(&first).await?.needs_migration(env).await?);
    assert!(lacks(&["Near", "Away", "Halfway"]).await?.is_empty());
    assert_eq!(garden.branch("main").await?.revision(), stood);
    Ok(())
}

/// The fields `names` as 0.5 stored them.
fn fields(names: &[String]) -> Result<Vec<Fact>> {
    let mut said = Vec::new();
    for name in names {
        let of = blake3::hash(name.as_bytes()).as_bytes().to_base58();
        let id = Value::String(format!("xyz.late.plant/{name}"));
        for (the, is) in [
            ("db.attribute/id", id),
            ("db.attribute/as", Value::Entity("text:".parse()?)),
            ("db.attribute/pick", Value::Entity("last:".parse()?)),
        ] {
            said.push(Fact {
                the: the.parse()?,
                of: format!("the:{of}").parse()?,
                is,
            });
        }
    }
    Ok(said)
}

fn a_field() -> Result<Vec<Fact>> {
    fields(&["name".to_owned()])
}

/// [`a_field`], as a device writes it: past what checks a document.
async fn bring_a_field(garden: &Garden, branch: &Branch) -> Result<()> {
    bring(garden, branch, a_field()?).await
}

async fn bring(garden: &Garden, branch: &Branch, facts: Vec<Fact>) -> Result<()> {
    let mut brought = branch.transaction();
    for fact in facts {
        brought = brought.assert(Raw(fact));
    }
    let brought = brought.commit().perform(&garden.session).await?;
    brought.publish().perform(&garden.session).await?;
    Ok(())
}

/// A definition of 0.5 that a peer brings to a space of this release does not
/// shut it: it is set aside with why, once, and the space reads and saves.
#[tokio::test]
async fn it_stays_open_with_what_a_peer_brings_late() -> Result<()> {
    let garden = Garden::open().await?;
    let env = &garden.session;
    let reactor = garden.reactor().await?;
    let main = || reactor.repository("garden").branch("main");
    main().migrate_once(env).await?.context("a move")?;
    assert!(!main().migration_pending(env).await?);
    let kept = "xyz.tonk.migration/kept";
    let branch = garden.branch("main").await?;
    let before = garden.facts(&branch, kept).await?;

    let far = garden.branch("far").await?;
    let head = branch.revision().context("a head")?;
    far.reset(head).perform(env).await?;
    bring_a_field(&garden, &far).await?;
    let session = main().acquire(env).await?;
    let far = garden.branch("far").await?;
    session.handle().set_upstream(&far).perform(env).await?;
    let pulled = main().pull(Download::MinimalRanges).perform(env).await?;
    assert!(pulled.is_some());

    // Neither a save nor an opening looks for it.
    assert!(!main().migration_pending(env).await?);
    assert!(main().migrate_once(env).await?.is_none());
    let report = main().convert_late(env).await?.context("a report")?;
    let refused = report.entries.iter();
    let refused = refused.filter(|entry| entry.became == Err(Kept::Unused));
    assert_eq!(refused.count(), 1);
    assert!(main().convert_late(env).await?.is_none());
    let branch = garden.branch("main").await?;
    let after = garden.facts(&branch, kept).await?;
    assert_eq!(after.difference(&before).count(), 1, "{after:?}");
    // The library was not put in again.
    let installed = installs::installed(&branch, env).await;
    assert_eq!(installed.map_err(anyhow::Error::msg)?.len(), 1);

    let save = main().transaction();
    let save = save.assert(text("xyz.pets.pet/name", "pet:late", "Rex")?);
    save.commit().perform(env).await?;
    Ok(())
}

const HOLDS: &str = "xyz.late.shelf/holds";
const PLANT: &str = "concept:4oTTKR2tBU7uRYcDKhVFYZWDvVpEXXLR8DPVvpkSVYH8";

/// A concept of 0.5 and three shelves that hold it by what 0.5 called it.
fn a_concept() -> Result<Vec<Fact>> {
    let mut said = a_field()?;
    let field = said[0].of.to_string();
    for (the, of, is) in [
        ("db.meta/concept", PLANT, PLANT),
        ("db.name/referent", "id:late/plant", PLANT),
        ("db.concept.with/name", PLANT, field.as_str()),
        (HOLDS, "shelf:1", PLANT),
        (HOLDS, "shelf:2", PLANT),
        (HOLDS, "shelf:3", PLANT),
    ] {
        said.push(Fact {
            the: the.parse()?,
            of: of.parse()?,
            is: Value::Entity(is.parse()?),
        });
    }
    Ok(said)
}

/// Two devices with a space of this release and the server of both, to which
/// a third has brought [`a_concept`]. Neither has looked at it.
async fn two_with_a_late_concept(endpoint: &str) -> Result<(Garden, Garden)> {
    let one = Garden::open().await?;
    let branch = one.serve("main", endpoint).await?;
    let opened = one.reactor().await?;
    let opened = opened.repository("garden").branch("main");
    opened.migrate_once(&one.session).await?.context("a move")?;
    branch.refresh(&one.session).await?;
    bring(&one, &branch, a_concept()?).await?;
    let branch = one.branch("main").await?;
    branch.push().perform(&one.session).await?;
    let two = one.copy().await?;
    Ok((one, two))
}

/// What came late to two devices is converted once, by the one whose server
/// takes it first. So what a person changes or takes back on that one stands,
/// though the other looked at the same thing meanwhile (dialog-db#2657).
#[tokio::test]
async fn it_converts_late_data_once_for_two_devices() -> Result<()> {
    let server = UcanServer::start(1 << 24).await?;
    let (garden, _) = two_with_a_late_concept(&server.endpoint).await?;
    // The other device writes with a key of its own, as a branch does.
    let device = garden.serve("device", &server.endpoint).await?;
    device
        .pull(Download::MinimalRanges)
        .perform(&garden.session)
        .await?;
    let (one, two) = (&garden, &garden);
    let (here, there) = (one.reactor().await?, two.reactor().await?);
    let here = || here.repository("garden").branch("main");
    let there = || there.repository("garden").branch("device");
    here()
        .convert_late(&one.session)
        .await?
        .context("a report")?;
    // The other has not pulled: it is refused, and leaves what is there.
    let before = two.branch("device").await?.revision();
    assert!(there().convert_late(&two.session).await?.is_none());
    assert!(there().acquire(&two.session).await?.state.keeps_late());
    assert_eq!(two.branch("device").await?.revision(), before);
    let save = there().transaction();
    let save = save.assert(text("xyz.pets.pet/name", "pet:late", "Rex")?);
    save.commit().perform(&two.session).await?;

    let branch = one.branch("main").await?;
    let held = one.facts(&branch, HOLDS).await?;
    let now = held.iter().map(|(_, is)| is).next().context("a plant")?;
    assert_ne!(now, PLANT);
    let raw = |of: &str, is: &str| -> Result<Raw> {
        let is = Value::Entity(is.parse()?);
        Ok(Raw(Fact {
            the: HOLDS.parse()?,
            of: of.parse()?,
            is,
        }))
    };
    let change = here().transaction().assert(raw("shelf:1", "plant:mine")?);
    let change = change.retract(raw("shelf:2", now)?);
    change.commit().perform(&one.session).await?;
    let branch = one.branch("main").await?;
    branch.push().perform(&one.session).await?;

    there()
        .pull(Download::MinimalRanges)
        .perform(&two.session)
        .await?;
    assert!(there().convert_late(&two.session).await?.is_none());
    assert!(!there().acquire(&two.session).await?.state.keeps_late());
    let expected = BTreeSet::from([
        ("shelf:1".to_owned(), "plant:mine".to_owned()),
        ("shelf:3".to_owned(), now.clone()),
    ]);
    let branch = two.branch("device").await?;
    assert_eq!(two.facts(&branch, HOLDS).await?, expected);
    let names = two.facts(&branch, "xyz.pets.pet/name").await?;
    assert!(names.contains(&("pet:late".to_owned(), "Rex".to_owned())));
    branch.push().perform(&two.session).await?;
    let branch = one.branch("main").await?;
    branch
        .pull(Download::MinimalRanges)
        .perform(&one.session)
        .await?;
    let branch = one.branch("main").await?;
    assert_eq!(one.facts(&branch, HOLDS).await?, expected);
    Ok(())
}

/// A save that lands while late data is sent does not wait for it and is not
/// lost, and what the server took is not made a second time.
#[tokio::test]
async fn it_saves_while_late_data_is_sent() -> Result<()> {
    let server = UcanServer::start(1 << 24).await?;
    let (one, two) = two_with_a_late_concept(&server.endpoint).await?;
    let one = Arc::new(one);
    let running = Arc::new(std::sync::OnceLock::<Reactor>::new());
    let (saver, saves) = (one.clone(), running.clone());
    let meanwhile = Meanwhile::new(async move {
        let reactor = saves.get().expect("a reactor");
        save(reactor, "Rex", &saver.session)
            .await
            .expect("it saves");
    });
    let reactor = one.reactor_with(meanwhile.clone()).await?;
    let reactor = running.get_or_init(|| reactor);
    let main = || reactor.repository("garden").branch("main");
    main().convert_late(&one.session).await?;
    assert!(meanwhile.is_over().await);
    for _ in 0..2 {
        main()
            .pull(Download::MinimalRanges)
            .perform(&one.session)
            .await?;
        main().convert_late(&one.session).await?;
    }
    let branch = one.branch("main").await?;
    assert!(!needed(&branch, &one.session).await?);
    let names = one.facts(&branch, "xyz.pets.pet/name").await?;
    assert!(names.contains(&("pet:late".to_owned(), "Rex".to_owned())));
    assert_eq!(one.facts(&branch, HOLDS).await?.len(), 3);
    branch.push().perform(&one.session).await?;
    let other = two.branch("main").await?;
    other
        .pull(Download::MinimalRanges)
        .perform(&two.session)
        .await?;
    let other = two.branch("main").await?;
    assert_eq!(other.revision(), branch.revision());
    Ok(())
}

/// One who may only read sees late data once somebody who may write has
/// converted it. Its own is refused, and not made again after every pull, but
/// when something comes. What is there otherwise reads and saves as before.
#[tokio::test]
async fn it_leaves_late_data_to_who_may_write() -> Result<()> {
    let server = UcanServer::start(1 << 24).await?;
    let gate = Gate::before(&server).await?;
    let (one, _) = two_with_a_late_concept(&gate.endpoint).await?;
    let env = &one.session;
    let reactor = one.reactor().await?;
    let main = || reactor.repository("garden").branch("main");
    let before = one.branch("main").await?.revision();
    gate.is(Gate::REVOKED);
    assert!(main().convert_late(env).await?.is_none());
    assert!(main().acquire(env).await?.state.keeps_late());
    assert_eq!(one.branch("main").await?.revision(), before);

    // It would be taken now, so that nothing is made shows that none is tried.
    gate.is(Gate::OPEN);
    main().pull(Download::MinimalRanges).perform(env).await?;
    assert!(main().convert_late(env).await?.is_none());
    assert!(main().acquire(env).await?.state.keeps_late());
    save(&reactor, "Rex", env).await?;

    let writer = one.serve("writer", &server.endpoint).await?;
    writer.pull(Download::MinimalRanges).perform(env).await?;
    let reads = one.reactor().await?;
    let other = reads.repository("garden").branch("writer");
    other.convert_late(env).await?.context("a report")?;
    main().pull(Download::MinimalRanges).perform(env).await?;
    assert!(main().convert_late(env).await?.is_none());
    assert!(!main().acquire(env).await?.state.keeps_late());
    let branch = one.branch("main").await?;
    assert!(!needed(&branch, env).await?);
    assert_eq!(one.facts(&branch, HOLDS).await?.len(), 3);
    Ok(())
}

/// A device that has its access back, and nothing new to pull, converts what
/// it was refused once the server took a push of it.
#[tokio::test]
async fn it_converts_late_data_once_a_push_is_taken_again() -> Result<()> {
    let server = UcanServer::start(1 << 24).await?;
    let gate = Gate::before(&server).await?;
    let (one, _) = two_with_a_late_concept(&gate.endpoint).await?;
    let env = &one.session;
    let reactor = one.reactor().await?;
    let main = || reactor.repository("garden").branch("main");
    gate.is(Gate::REVOKED);
    assert!(main().convert_late(env).await?.is_none());
    save(&reactor, "Rex", env).await?;
    assert!(main().push().perform(env).await.is_err());
    gate.is(Gate::OPEN);
    assert!(main().convert_late(env).await?.is_none(), "nobody asks");

    assert!(main().push().perform(env).await?.is_some());
    main().convert_late(env).await?.context("a report")?;
    assert!(!main().acquire(env).await?.state.keeps_late());
    Ok(())
}

/// Late data waits where the server is out of reach, and where the person
/// paused the space, of which nothing is sent then. What was imported here is
/// converted all the same: no other device has it.
#[tokio::test]
async fn it_leaves_late_data_until_it_can_be_sent() -> Result<()> {
    let server = UcanServer::start(1 << 24).await?;
    let gate = Gate::before(&server).await?;
    let (one, two) = two_with_a_late_concept(&gate.endpoint).await?;
    let paused = two.branch("main").await?;
    let replica = tonk_schema::Replica::new(two.peer.did(), paused.of().clone());
    let pause = Fact {
        the: "xyz.tonk.sync/enabled".parse()?,
        of: replica.this().clone(),
        is: Value::Boolean(false),
    };
    bring(&two, &paused, vec![pause]).await?;
    gate.is(Gate::CLOSED);
    for garden in [&one, &two] {
        let env = &garden.session;
        let before = garden.branch("main").await?.revision();
        let reactor = garden.reactor().await?;
        let main = || reactor.repository("garden").branch("main");
        match (main().convert_late(env).await, std::ptr::eq(garden, &two)) {
            (Ok(None), false) | (Err(ReactorError::Paused), true) => {}
            (looked, _) => panic!("{looked:?}"),
        }
        assert!(main().acquire(env).await?.state.keeps_late());
        assert_eq!(garden.branch("main").await?.revision(), before);

        let reactor = garden.reactor().await?;
        let main = || reactor.repository("garden").branch("main");
        assert!(main().convert_imported(env).await?.is_some());
        assert!(!main().acquire(env).await?.state.keeps_late());
    }
    let third = one.copy().await?;
    let served = third.serve("served", &server.endpoint).await?;
    served
        .pull(Download::MinimalRanges)
        .perform(&third.session)
        .await?;
    let served = third.branch("served").await?;
    assert!(needed(&served, &third.session).await?, "nothing was sent");
    Ok(())
}

/// An import can bring one as well, to a space that has said already that it
/// has nothing to move.
#[tokio::test]
async fn it_looks_again_after_an_import() -> Result<()> {
    let garden = Garden::open().await?;
    let env = &garden.session;
    let reactor = garden.reactor().await?;
    let main = || reactor.repository("garden").branch("main");
    main().migrate_once(env).await?.context("a move")?;
    assert!(main().convert_late(env).await?.is_none());

    let rows = futures_util::stream::iter(a_field()?.into_iter().map(Ok));
    let imported = main().import(rows).perform(env).await;
    let imported = imported.map_err(|error| anyhow::anyhow!("{error}"))?;
    assert!(imported.left_out.is_empty(), "{:?}", imported.left_out);

    let report = main().convert_late(env).await?.context("a report")?;
    let refused = report.entries.iter();
    let refused = refused.filter(|entry| entry.became == Err(Kept::Unused));
    assert_eq!(refused.count(), 1);
    Ok(())
}

/// Nor does it where it cannot be looked at: with the server out of reach and
/// no library to read, what came late waits, and the space saves.
#[tokio::test]
async fn it_saves_while_what_came_late_waits() -> Result<()> {
    let garden = Garden::open().await?;
    let env = &garden.session;
    let moving = garden.reactor().await?;
    let moving = moving.repository("garden").branch("main");
    moving.migrate_once(env).await?.context("a move")?;
    bring_a_field(&garden, &garden.branch("main").await?).await?;
    garden.serve("main", "http://127.0.0.1:9").await?;

    let reactor = Reactor::new(garden.peer.credential().clone());
    let state = RepositoryState::new(Arc::new(garden.space().await?));
    reactor
        .repos()
        .write()
        .insert("garden".to_owned(), Arc::new(state));
    let main = || reactor.repository("garden").branch("main");
    assert!(!main().migration_pending(env).await?);
    assert!(main().convert_late(env).await?.is_none());
    let save = main().transaction();
    let save = save.assert(text("xyz.pets.pet/name", "pet:late", "Rex")?);
    save.commit().perform(env).await?;
    let names = garden.branch("main").await?;
    let names = garden.facts(&names, "xyz.pets.pet/name").await?;
    assert!(names.contains(&("pet:late".to_owned(), "Rex".to_owned())));
    Ok(())
}

async fn save<Env>(reactor: &Reactor, name: &str, env: &Env) -> Result<()>
where
    Env: LoadProvider + BranchOpenProvider + SettleProvider + MoveProvider,
{
    let save = reactor.repository("garden").branch("main").transaction();
    let save = save.assert(text("xyz.pets.pet/name", "pet:late", name)?);
    save.commit().perform(env).await?;
    Ok(())
}

/// A device that has not fetched the space's definitions saves without its
/// server, also where a pull has just brought something. What came late is
/// looked for once the server is there again, and set aside.
#[tokio::test]
async fn it_saves_offline_what_it_cannot_look_through() -> Result<()> {
    let garden = Garden::open().await?;
    let reactor = garden.reactor().await?;
    let moving = reactor.repository("garden").branch("main");
    let moved = moving.migrate_once(&garden.session).await?;
    moved.context("a move")?;
    // More definitions than a save reads.
    let many: Vec<_> = (0..400).map(|at| format!("late-{at}")).collect();
    bring(&garden, &garden.branch("main").await?, fields(&many)?).await?;
    let garden = Garden::opened(garden.root).await?;
    save(&garden.reactor().await?, "Max", &garden.session).await?;

    let branch = garden.branch("main").await?;
    let far = garden.branch("far").await?;
    let head = branch.revision().context("a head")?;
    far.reset(head).perform(&garden.session).await?;
    bring_a_field(&garden, &far).await?;
    let far = garden.branch("far").await?;
    branch.set_upstream(&far).perform(&garden.session).await?;

    let garden = Garden::opened(garden.root).await?;
    let reactor = garden.reactor().await?;
    let main = reactor.repository("garden").branch("main");
    let pulled = main.pull(Download::MinimalRanges).perform(&garden.session);
    pulled.await?.context("a head")?;

    // Only what a save reads after that is on the device: a copy of it tells.
    // It is read as from a remote, so that nothing is read ahead.
    let copy = garden.copy().await?;
    let env = Failing::cold(copy.session.clone());
    env.slowly();
    save(&copy.reactor().await?, "Rex", &env).await?;
    let held = env.asked();
    let copy = garden.copy().await?;
    let env = Failing::cold(copy.session.clone());
    env.slowly();
    needed(&copy.branch("main").await?, &env).await?;
    let asked = env.asked();
    let missing: Vec<_> = asked.difference(&held).cloned().collect();
    assert!(!missing.is_empty());

    let garden = Garden::opened(garden.root).await?;
    let env = Failing::cold(garden.session.clone());
    env.slowly();
    for node in missing {
        env.fail(node);
    }
    let reactor = garden.reactor().await?;
    let main = || reactor.repository("garden").branch("main");
    // The row of a save's revision lies wherever its address falls, which may
    // be in a block that is missing. The next save's falls elsewhere.
    let mut landed = false;
    for _ in 0..50 {
        landed = landed || save(&reactor, "Rex", &env).await.is_ok();
    }
    assert!(landed);
    assert!(!main().migration_pending(&env).await?);
    let asked = needed(main().acquire(&env).await?.handle(), &env).await;
    assert!(matches!(asked, Err(MigrationError::Read(_))), "{asked:?}");
    assert!(main().convert_late(&env).await?.is_none());

    env.heal();
    // It is not asked again before a pull has reached the server.
    assert!(main().convert_late(&env).await?.is_none());
    main().pull(Download::MinimalRanges).perform(&env).await?;
    let report = main().convert_late(&env).await?.context("a report")?;
    let mut set_aside = report.entries.iter();
    assert!(set_aside.any(|entry| entry.became == Err(Kept::Unused)));
    let names = garden.branch("main").await?;
    let names = garden.facts(&names, "xyz.pets.pet/name").await?;
    assert!(names.contains(&("pet:late".to_owned(), "Rex".to_owned())));
    Ok(())
}

/// What an opening and a save wait for before they read and write: no block of
/// what the space defines, on a device that holds none, nor after a pull.
#[tokio::test]
async fn it_waits_for_no_definition() -> Result<()> {
    let garden = Garden::open().await?;
    let reactor = garden.reactor().await?;
    let moving = reactor.repository("garden").branch("main");
    let moved = moving.migrate_once(&garden.session).await?;
    moved.context("a move")?;

    let garden = Garden::opened(garden.root).await?;
    let env = Counting::new(garden.session.clone());
    let env = env.as_remote().on_demand().await;
    let reactor = garden.reactor().await?;
    let main = || reactor.repository("garden").branch("main");
    main().acquire(&env).await?;
    let waited = async {
        assert!(!main().migration_pending(&env).await?);
        main().migrate_once(&env).await
    };
    let (moved, waited) = env.rounds(Order::ALL[0], waited).await;
    assert!(moved?.is_none());
    let (found, beside) = env.rounds(Order::ALL[0], main().convert_late(&env)).await;
    assert!(found?.is_none());
    assert!(waited.is_empty(), "{waited:?}");
    assert!(beside.len() > 1, "{beside:?}");
    Ok(())
}

/// A component a person put in by hand, which records no install, is there
/// after the move as this release ships it, and once.
#[tokio::test]
async fn it_moves_a_component_that_was_put_in_by_hand() -> Result<()> {
    let garden = Garden::of(TABLE).await?;
    let env = &garden.session;
    let reactor = garden.reactor().await?;
    let main = || reactor.repository("garden").branch("main");
    main().migrate_once(env).await?.context("a move")?;

    let branch = garden.branch("main").await?;
    let names = garden.facts(&branch, "db.name/referent").await?;
    let names = names.iter().filter(|name| name.0 == "id:sheet/table");
    assert_eq!(names.count(), 1);
    let installed = installs::installed(&branch, env).await;
    let installed = installed.map_err(anyhow::Error::msg)?;
    let sources: Vec<&str> = installed.iter().map(|at| at.source.as_str()).collect();
    assert_eq!(sources.len(), 2, "{sources:?}");
    assert!(sources.contains(&"/library/table.clj"), "{sources:?}");
    let titles = garden.facts(&branch, "xyz.tonk.table/name").await?;
    assert!(
        titles.iter().any(|title| title.1.contains("My own table")),
        "{titles:?}"
    );
    Ok(())
}

/// Take what `the` says of anything off `branch`, as a peer can.
async fn takes_away(garden: &Garden, branch: &Branch, the: &str) -> Result<usize> {
    let env = &garden.session;
    let facts = Selector::new().the(the.parse::<Relation>()?);
    let facts = branch.claims().select(facts).to_owned().perform(env);
    let facts: Vec<Fact> = facts.await?.try_collect().await?;
    let taken = facts.len();
    let mut away = Changes::new();
    for fact in facts {
        Raw(fact).retract(&mut away);
    }
    arrive(branch, env, away).await?;
    Ok(taken)
}

/// The mark a conversion leaves.
const RAN: &str = "xyz.tonk.migration/ran";

/// A concept as this release stores it.
const CONCEPT: &str = "dialog.concept/value";

/// What `main` holds of a library, and the pets that a person has.
async fn holds(garden: &Garden) -> Result<[BTreeSet<(String, String)>; 3]> {
    let main = garden.branch("main").await?;
    Ok([
        garden.facts(&main, "dialog.rule/derives").await?,
        garden.facts(&main, CONCEPT).await?,
        garden.facts(&main, "xyz.pets.pet/name").await?,
    ])
}

/// `main` pulls a head that a peer brought back to an earlier layout, by a
/// program that was told to convert nothing. It opens, reads, saves and is
/// pushed.
async fn stays_open(garden: &Garden, told: &str) -> Result<()> {
    let env = &garden.session;
    let reactor = garden.reactor().await?.with_libraries(Arc::new(Bundled));
    let main = || reactor.repository("garden").branch("main");
    let far = garden.branch("far").await?;
    let session = main().acquire(env).await?;
    session.handle().set_upstream(&far).perform(env).await?;
    main().pull(Download::MinimalRanges).perform(env).await?;
    assert!(
        session.handle().needs_migration(env).await?,
        "{told}: the head came as the peer left it"
    );
    let moved = main().migrate_once(env).await;
    assert!(matches!(moved, Ok(Some(_))), "{told}: {moved:?}");
    assert!(!main().migration_pending(env).await?, "{told}");
    let save = main().transaction();
    let save = save.assert(text("xyz.pets.pet/name", "pet:after", "Rex")?);
    save.commit().perform(env).await?;
    let pushed = main().push().perform(env).await?;
    assert!(pushed.is_some(), "{told}");
    let far = garden.branch("far").await?;
    assert!(!far.needs_migration(env).await?, "{told}: cured for all");
    Ok(())
}

/// A space of this release whose head a peer brings back in the layout of an
/// earlier one is opened by a program that converts nothing, whatever the peer
/// took away with it, and is as it was.
#[tokio::test]
async fn it_stays_open_where_its_head_comes_in_an_earlier_layout() -> Result<()> {
    for (told, taken) in [
        ("as it is", &[][..]),
        ("without the mark", &[RAN]),
        ("without its concepts", &[RAN, CONCEPT]),
    ] {
        let garden = Garden::open().await?;
        let env = &garden.session;
        let reactor = garden.reactor().await?;
        let main = || reactor.repository("garden").branch("main");
        main().migrate_once(env).await?.context("a move")?;
        assert!(!main().migration_pending(env).await?);
        let main = garden.branch("main").await?;
        let far = garden.branch("far").await?;
        far.reset(main.revision().context("a head")?)
            .perform(env)
            .await?;
        for the in taken {
            assert!(takes_away(&garden, &far, the).await? > 0, "{the}");
        }
        write_earlier(&garden, &far, "Far").await?;
        let before = holds(&garden).await?;
        stays_open(&garden, told).await?;
        let after = holds(&garden).await?;
        assert!(after[0].is_superset(&before[0]), "{told}: the rules");
        assert_eq!(after[2].difference(&before[2]).count(), 2, "{told}");
        if taken.len() < 2 {
            assert_eq!(after[0], before[0], "{told}: no library a second time");
            assert_eq!(after[1], before[1], "{told}: the concepts");
        } else {
            assert!(after[1].len() > 100, "{told}: the library is put in again");
        }
    }
    Ok(())
}

/// The same on a device that joins the space with that head, and has not seen
/// it before: what the space holds says so, whichever of it a peer took away.
#[tokio::test]
async fn it_opens_a_space_it_joins_in_an_earlier_layout() -> Result<()> {
    for taken in [&[][..], &[RAN], &[RAN, CONCEPT]] {
        let garden = Garden::open().await?;
        let env = &garden.session;
        // Nothing here asks what the space is once it is converted, so that
        // this device keeps no answer.
        let main = garden.branch("main").await?;
        let converting = Converting(Bundled);
        dialog_reactor::migrate(&main, &converting, env)
            .await?
            .context("a move")?;
        for the in taken {
            assert!(takes_away(&garden, &main, the).await? > 0, "{the}");
        }
        write_earlier(&garden, &main, "Far").await?;
        let reactor = garden.reactor().await?.with_libraries(Arc::new(Bundled));
        let main = || reactor.repository("garden").branch("main");
        let moved = main().migrate_once(env).await;
        assert!(matches!(moved, Ok(Some(_))), "{taken:?}: {moved:?}");
        let save = main().transaction();
        let save = save.assert(text("xyz.pets.pet/name", "pet:after", "Rex")?);
        save.commit().perform(env).await?;
    }
    Ok(())
}

/// A peer that writes what this release writes into a space of an earlier one
/// keeps nothing of it from being converted: it comes to what it comes to
/// without that, the library with it.
#[tokio::test]
async fn it_converts_in_full_whatever_a_peer_says_of_a_space() -> Result<()> {
    let mut came_to = Vec::new();
    for forged in [false, true] {
        let garden = Garden::open().await?;
        let env = &garden.session;
        let main = garden.branch("main").await?;
        write_earlier(&garden, &main, "Far").await?;
        if forged {
            main.migrate().alone().perform(env).await?;
            let mut write = Changes::new();
            text(RAN, "tonk:migration", "0.6")?.assert(&mut write);
            text(CONCEPT, "tonk/member:", "nothing")?.assert(&mut write);
            arrive(&main, env, write).await?;
            write_earlier(&garden, &main, "Far").await?;
        }
        let reactor = garden.reactor().await?;
        let reactor = match forged {
            true => reactor.with_libraries(Arc::new(Bundled)),
            false => reactor,
        };
        let main = reactor.repository("garden").branch("main");
        let report = main.migrate_once(env).await?.context("a move")?;
        let entries: Vec<String> = report
            .entries
            .iter()
            .map(|entry| format!("{} {}", entry.of, entry.became.is_ok()))
            .collect();
        let [rules, mut concepts, pets] = holds(&garden).await?;
        concepts.retain(|concept| concept.1 != "nothing");
        came_to.push((entries, rules, concepts, pets));
    }
    let [honest, forged] = &came_to[..] else {
        anyhow::bail!("two spaces");
    };
    assert!(
        honest.0.len() > 5 && honest.2.len() > 100,
        "{}",
        honest.2.len()
    );
    assert_eq!(honest, forged);
    Ok(())
}

/// Check `text` on `branch`, as `tonk eval` does, and write what it asserts.
/// The rows it answers.
async fn says(garden: &Garden, branch: &Branch, text: &str) -> Result<Vec<String>> {
    let env = &garden.session;
    let mut analyzer = Analyzer::new()?;
    let checked = check_on(&analyzer, branch, text, env).await?;
    if let Some(refused) = checked.refusals().next() {
        anyhow::bail!("{text}: {}", refused.message);
    }
    if !dialog_notation::parse(text)?
        .iter()
        .all(dialog_notation::is_question)
    {
        apply(&mut analyzer, branch, &checked, env).await?;
        branch.refresh(env).await?;
        return Ok(Vec::new());
    }
    let mut rows = Vec::new();
    for form in answer(branch, &checked, env).await.forms {
        rows.extend(form.answered?.iter().map(ToString::to_string));
    }
    rows.sort();
    Ok(rows)
}

/// A member's device writes a concept of this release into a space of an
/// earlier one that nobody converted, past tonk. Another device converts the
/// rest of it, in whichever layout the head comes: what the earlier release
/// made and what the member wrote both answer.
#[tokio::test]
async fn it_converts_the_rest_of_a_space_that_a_member_wrote_into() -> Result<()> {
    for earlier in [false, true] {
        let garden = Garden::open().await?;
        let env = &garden.session;
        let far = garden.branch("far").await?;
        let main = garden.branch("main").await?;
        let head = main.revision().context("a head")?;
        far.reset(head).perform(env).await?;
        far.migrate().alone().perform(env).await?;
        let note = "(concept :note/title :the com.example.note/title :as text)
                    (assert (id:note :note/title \"Milk\"))";
        says(&garden, &far, note).await?;
        if earlier {
            write_earlier(&garden, &far, "Far").await?;
        }

        let reactor = garden.reactor().await?.with_libraries(Arc::new(Bundled));
        let main = || reactor.repository("garden").branch("main");
        let session = main().acquire(env).await?;
        session.handle().set_upstream(&far).perform(env).await?;
        session
            .handle()
            .reset(far.revision().context("a head")?)
            .perform(env)
            .await?;
        let report = main().migrate_once(env).await?.context("a move")?;
        assert!(report.entries.len() > 5, "{earlier}: {report:?}");
        assert!(!main().migration_pending(env).await?, "{earlier}");

        let main = garden.branch("main").await?;
        let pets = says(&garden, &main, "(?p :pets/pet ?pet)").await?;
        assert!(pets.len() >= 3, "{earlier}: {pets:?}");
        let notes = says(&garden, &main, "(?n :note/title ?title)").await?;
        assert_eq!(notes, ["(id:note :note/title \"Milk\")"], "{earlier}");
        let [_, concepts, _] = holds(&garden).await?;
        assert!(concepts.len() > 100, "{earlier}: the library is put in");
    }
    Ok(())
}

/// The branch beside `main` holds nothing that says of which release it is.
/// `main` says it for both.
#[tokio::test]
async fn it_asks_main_of_the_branch_beside_it() -> Result<()> {
    let garden = Garden::open().await?;
    let env = &garden.session;
    let meta = garden.branch("meta").await?;
    let note = meta.transaction();
    let note = note.assert(text("xyz.pets.pet/name", "pet:a", "A")?);
    note.commit()
        .perform(env)
        .await?
        .publish()
        .perform(env)
        .await?;
    write_earlier(&garden, &meta, "Beside").await?;

    // Of a space that nobody converted it waits, as `main` does.
    let asks = garden.reactor().await?.with_libraries(Arc::new(Bundled));
    let beside = || asks.repository("garden").branch("meta");
    let held = beside().migrate_once(env).await;
    assert!(matches!(held, Err(ReactorError::Held { .. })), "{held:?}");
    let held = beside().may_sync(env).await;
    assert!(matches!(held, Err(ReactorError::Held { .. })), "{held:?}");

    let converts = garden.reactor().await?;
    let main = converts.repository("garden").branch("main");
    main.migrate_once(env).await?.context("a move")?;
    let asks = garden.reactor().await?.with_libraries(Arc::new(Bundled));
    let beside = || asks.repository("garden").branch("meta");
    // Here it went along with `main`: what that was is recorded in it.
    beside().migrate_once(env).await?;
    let save = beside().transaction();
    let save = save.assert(text("xyz.pets.pet/name", "pet:after", "Rex")?);
    save.commit().perform(env).await?;
    Ok(())
}

/// The libraries of a trial whose person asked for one branch.
struct AskedFor(Asked);

#[async_trait::async_trait]
impl Libraries for AskedFor {
    async fn text(&self, source: &str) -> Result<String, String> {
        Bundled.text(source).await
    }

    fn converts(&self, asked: &Asked) -> bool {
        self.0.covers(asked)
    }
}

/// Who asks for the move of one account of a profile asks for that one, also
/// while tonk is open: the other is not moved, not synced and not signed in
/// to. What the profile keeps for itself goes with either, and its own space,
/// which follows no account, with none.
#[tokio::test]
async fn it_moves_one_account_where_that_one_was_asked_for() -> Result<()> {
    let garden = Garden::of(ACCOUNT).await?;
    let env = &garden.session;
    let main = garden.branch("main").await?;
    let head = main.revision().context("a head")?;
    for name in ["second", "alone", "roster"] {
        let branch = garden.branch(name).await?;
        branch.reset(head.clone()).perform(env).await?;
    }
    garden
        .follow("second", main.of().clone(), "http://127.0.0.1:9")
        .await?;
    let server = UcanServer::start(1 << 24).await?;
    let main = garden.serve("main", &server.endpoint).await?;

    // The peers above are written to it, in this release's form.
    let meta = garden.branch("meta").await?;
    tonk_migration::helpers::disown(&meta, env).await?;
    meta.rekey_storage(0).perform(env).await?;
    let mut laid = meta.revision().context("a head")?;
    laid.format = Fields::at_level(0);
    laid.signature = Attest::new(laid.payload()).perform(env).await?;
    meta.reset(laid).perform(env).await?;
    assert!(is_unconverted(&meta, env).await?);

    let asked = Arc::new(AskedFor(Asked::of(&main)));
    let reactor = garden.reactor().await?.with_libraries(asked.clone());
    let opened = |name: &'static str| reactor.repository("garden").branch(name);
    for name in ["second", "alone"] {
        let before = garden.branch(name).await?;
        let held = opened(name).migrate_once(env).await;
        assert!(matches!(held, Err(ReactorError::Held { .. })), "{held:?}");
        let held = opened(name).may_sync(env).await;
        assert!(matches!(held, Err(ReactorError::Held { .. })), "{held:?}");
        let taken = takes(&*asked, &Asked::of(&before), &head);
        assert!(matches!(taken, Err(ReactorError::Held { .. })), "{taken:?}");
        let after = garden.branch(name).await?.revision();
        assert_eq!(after, before.revision(), "{name}");
    }
    // Asked for the second alone, what the profile keeps for itself is moved
    // and `main` stays.
    let second = garden.branch("second").await?;
    let further = Arc::new(AskedFor(Asked::of(&second)));
    let further = garden.reactor().await?.with_libraries(further);
    let of_further = |name: &'static str| further.repository("garden").branch(name);
    let held = of_further("main").migrate_once(env).await;
    assert!(matches!(held, Err(ReactorError::Held { .. })), "{held:?}");
    for name in ["meta", "roster"] {
        let moved = of_further(name).migrate_once(env).await?;
        moved.with_context(|| format!("{name} was not moved"))?;
    }
    assert!(garden.branch("main").await?.needs_migration(env).await?);

    takes(&*asked, &Asked::of(&main), &head)?;
    let moved = opened("main").migrate_once(env).await?;
    moved.context("main was not moved")?;
    Ok(())
}

/// A branch that follows an account of its own beside a converted `main`, as
/// the second account of a profile does, speaks for itself: other devices of
/// the earlier release keep that account, and nobody asked to move it.
#[tokio::test]
async fn it_leaves_a_second_account_that_nobody_asked_to_move() -> Result<()> {
    let garden = Garden::of(ACCOUNT).await?;
    let env = &garden.session;
    let main = garden.branch("main").await?;
    let head = main.revision().context("a head")?;
    let second = garden.branch("second").await?;
    second.reset(head).perform(env).await?;
    let other = main.of().clone();
    let second = garden.follow("second", other, "http://127.0.0.1:9").await?;
    let head = second.revision();
    assert!(second.needs_migration(env).await?);
    let server = UcanServer::start(1 << 24).await?;
    garden.serve("main", &server.endpoint).await?;
    let reactor = garden.reactor().await?;
    let opened = reactor.repository("garden").branch("main");
    opened.migrate_once(env).await?.context("a move")?;

    let asks = garden.reactor().await?.with_libraries(Arc::new(Bundled));
    let opened = || asks.repository("garden").branch("second");
    let held = opened().migrate_once(env).await;
    assert!(matches!(held, Err(ReactorError::Held { .. })), "{held:?}");
    let held = opened().may_sync(env).await;
    assert!(matches!(held, Err(ReactorError::Held { .. })), "{held:?}");
    assert_eq!(garden.branch("second").await?.revision(), head);
    Ok(())
}

/// The library of a release whose person was not asked yet.
struct Unasked;

#[async_trait::async_trait]
impl Libraries for Unasked {
    async fn text(&self, source: &str) -> Result<String, String> {
        Bundled.text(source).await
    }

    fn converts(&self, _: &Asked) -> bool {
        false
    }

    fn goes_along(&self) -> bool {
        true
    }
}

/// Nobody asked to have the space moved. It is read as it is, and its server
/// is sent nothing. Once another device has moved it for everyone there is
/// nothing left to ask: this one goes along, with what it had not sent.
#[tokio::test]
async fn it_goes_along_unasked_with_what_another_device_moved() -> Result<()> {
    let names = "xyz.pets.pet/name";
    let garden = Garden::open().await?;
    let env = &garden.session;
    let head = garden.branch("main").await?.revision();
    let before = garden.branch(BEFORE).await?;
    let sent = garden.facts(&before, names).await?;
    let all = garden.facts(&garden.branch("main").await?, names).await?;
    let server = UcanServer::start(1 << 24).await?;
    let other = garden.branch("other").await?;
    let reset = before.revision().context("a head")?;
    other.reset(reset.clone()).perform(env).await?;
    let main = garden.serve("main", &server.endpoint).await?;

    let unasked = garden.reactor_with(Arc::new(Unasked)).await?;
    let opened = || unasked.repository("garden").branch("main");
    for _ in 0..2 {
        let held = opened().migrate_once(env).await;
        assert!(matches!(held, Err(ReactorError::Held { .. })), "{held:?}");
    }
    let aside = opened().read_aside(env).await?.context("it can be read")?;
    let aside = garden.branch(&aside).await?;
    assert!(garden.facts(&aside, names).await?.is_superset(&all));
    assert_eq!(
        garden.branch("main").await?.revision(),
        head,
        "left as it is"
    );
    let served = main.fetch().perform(env).await?;
    assert!(served.iter().all(|head| head.revision.is_none()));

    let reactor = garden.reactor().await?;
    let moved = reactor.repository("garden").branch("other");
    assert!(moved.migrate_once(env).await?.is_some());
    let other = garden.serve("other", &server.endpoint).await?;
    other.push().perform(env).await?;

    let state = opened().acquire(env).await?.state;
    state.retry_migration();
    let steps = state.steps();
    opened().migrate_once(env).await?;
    assert!(steps.has_changed()?, "how far it came was said");
    assert_eq!(*steps.borrow(), None, "and that it ended");
    let main = garden.branch("main").await?;
    assert!(!main.needs_migration(env).await?);
    let here = garden.facts(&main, names).await?;
    assert!(
        here.is_superset(&all) && here.is_superset(&sent),
        "{here:?}"
    );
    other.pull(Download::Everything).perform(env).await?;
    assert!(garden.facts(&other, names).await?.is_superset(&all));
    Ok(())
}
