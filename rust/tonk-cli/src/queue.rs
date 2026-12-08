//! A queue per branch for the writers on one machine.
//!
//! Several `tonk` processes can write to one replica at once: agents running
//! the CLI side by side, a sync, a command that records metadata. Each takes
//! its branch's [`Turn`] before it reads the head it will write over, and
//! keeps it until it has published, so no other local writer can move that
//! head in between. Writers on other branches never wait. Reads take no turn.
//!
//! A turn is an exclusive `flock` on a lock file under the replica, one per
//! branch: the kernel lets one process hold it, blocks the rest until it is
//! released, and releases it when its holder exits, crashed or not. It orders
//! writers one at a time; it does not promise who goes next.
//!
//! Within one task (or one thread, outside a task) a turn is re-entrant: a command that already holds a
//! branch's turn and calls into a writer that takes it again shares the turn
//! it has, rather than waiting on itself. Other tasks in the same process —
//! the commands a daemon runs side by side — wait their turn like other
//! processes do: the kernel lock orders processes, and a lock in memory
//! orders the tasks within one.
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

/// Directory under the replica that holds one lock file per branch.
const QUEUE_DIR: &str = "queue";

/// How often a queued writer runs its write again after losing to a writer
/// outside the queue (an older CLI, another tool on the same replica).
pub const OUTSIDE_ATTEMPTS: u32 = 8;

/// A branch's turn to write, held until dropped.
#[must_use = "a turn is released when dropped"]
pub struct Turn {
    path: PathBuf,
    _held: Arc<Held>,
}

impl std::fmt::Debug for Turn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Turn").field("path", &self.path).finish()
    }
}

/// One task's hold on a lock file: the file's `flock` and this process's
/// lock in memory for the same path. The file is released before the
/// memory lock, so the next task in this process takes a free file.
struct Held {
    file: Option<File>,
    _waiting: tokio::sync::OwnedMutexGuard<()>,
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.unlock();
        }
    }
}

/// Which task holds each lock file this process holds, and the hold its
/// re-entrant takes share. Weak so a turn dropped everywhere is released.
type Holders = HashMap<PathBuf, (Holder, std::sync::Weak<Held>)>;

/// Who holds a turn: a task, or the thread a future runs on outside any
/// task (a command the daemon runs on a thread of its own, or `main`).
type Holder = (Option<tokio::task::Id>, std::thread::ThreadId);

fn holder() -> Holder {
    (tokio::task::try_id(), std::thread::current().id())
}

fn holders() -> &'static Mutex<Holders> {
    static HOLDERS: OnceLock<Mutex<Holders>> = OnceLock::new();
    HOLDERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The lock in memory each lock file's takers in this process wait on.
fn waiting(path: &Path) -> Arc<tokio::sync::Mutex<()>> {
    static WAITING: OnceLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    WAITING
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .expect("queue registry poisoned")
        .entry(path.to_owned())
        .or_default()
        .clone()
}

/// The lock file for `branch` of the replica rooted at `root`.
pub fn lock_path(root: &Path, branch: &str) -> PathBuf {
    root.join(QUEUE_DIR)
        .join(format!("{}.lock", file_name(branch)))
}

/// A branch name as one file name: `/` and `%` are escaped, so two names
/// never share a file and a name never reaches outside the queue directory.
fn file_name(branch: &str) -> String {
    let mut name = String::with_capacity(branch.len());
    for (i, c) in branch.chars().enumerate() {
        match c {
            '%' => name.push_str("%25"),
            '/' => name.push_str("%2F"),
            '\\' => name.push_str("%5C"),
            // A DID's `:` is not allowed in a file name on every platform.
            ':' => name.push_str("%3A"),
            // A leading dot would hide the file, or name `.` or `..`.
            '.' if i == 0 => name.push_str("%2E"),
            c => name.push(c),
        }
    }
    name
}

/// The lock file for `branch` of a repository that lives outside any one
/// replica (the account repository in the profile), keyed by the
/// repository's DID under `root`, the profile's state directory.
pub fn repository_lock_path(root: &Path, repository: &str, branch: &str) -> PathBuf {
    root.join(QUEUE_DIR)
        .join(file_name(repository))
        .join(format!("{}.lock", file_name(branch)))
}

/// Wait for `branch`'s turn on the replica at `root`.
pub async fn take(root: &Path, branch: &str) -> io::Result<Turn> {
    take_at(lock_path(root, branch)).await
}

/// Wait for `branch`'s turn on the repository `repository`, whose lock
/// files live under `root` (see [`repository_lock_path`]).
pub async fn take_in(root: &Path, repository: &str, branch: &str) -> io::Result<Turn> {
    take_at(repository_lock_path(root, repository, branch)).await
}

async fn take_at(path: PathBuf) -> io::Result<Turn> {
    let task = holder();
    if let Some(held) = holders()
        .lock()
        .expect("queue registry poisoned")
        .get(&path)
        .filter(|(holder, _)| *holder == task)
        .and_then(|(_, held)| held.upgrade())
    {
        return Ok(Turn { path, _held: held });
    }
    let waiting = waiting(&path).lock_owned().await;
    let locking = path.clone();
    let file = tokio::task::spawn_blocking(move || lock(&locking))
        .await
        .map_err(io::Error::other)??;
    let held = Arc::new(Held {
        file: Some(file),
        _waiting: waiting,
    });
    let mut registry = holders().lock().expect("queue registry poisoned");
    registry.retain(|_, (_, weak)| weak.strong_count() > 0);
    registry.insert(path.clone(), (task, Arc::downgrade(&held)));
    Ok(Turn { path, _held: held })
}

/// Take `branch`'s turn on the replica at `root` only if no other writer
/// holds it now: `None` when one does. A turn this task already holds is
/// shared, as with [`take`].
pub fn try_take(root: &Path, branch: &str) -> io::Result<Option<Turn>> {
    let path = lock_path(root, branch);
    let task = holder();
    let mut registry = holders().lock().expect("queue registry poisoned");
    if let Some(held) = registry
        .get(&path)
        .filter(|(holder, _)| *holder == task)
        .and_then(|(_, held)| held.upgrade())
    {
        return Ok(Some(Turn { path, _held: held }));
    }
    let Ok(waiting) = waiting(&path).try_lock_owned() else {
        return Ok(None);
    };
    let file = open(&path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
        Err(std::fs::TryLockError::Error(error)) => return Err(error),
    }
    let held = Arc::new(Held {
        file: Some(file),
        _waiting: waiting,
    });
    registry.retain(|_, (_, weak)| weak.strong_count() > 0);
    registry.insert(path.clone(), (task, Arc::downgrade(&held)));
    Ok(Some(Turn { path, _held: held }))
}

fn lock(path: &Path) -> io::Result<File> {
    let file = open(path)?;
    file.lock()?;
    Ok(file)
}

fn open(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
}

/// How long a queued writer pauses after losing to a writer outside the
/// queue, before it reads the head again: 2, 4, 8 … 128 ms.
pub fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(1 << attempt.clamp(1, 7))
}

/// Whether a failed publish lost to another writer, either at the head's
/// version check or at the head cell's lock file, so that running the write
/// again over the new head can land it.
pub fn lost_race(error: &dialog_repository::CommitError) -> bool {
    use dialog_repository::{CommitError, PublishError};
    match error {
        CommitError::Publish(PublishError::VersionMismatch { .. }) => true,
        CommitError::Publish(PublishError::Storage(message)) => held_lock(message),
        other => {
            let message = other.to_string();
            message.contains("Version mismatch") || held_lock(&message)
        }
    }
}

/// The file store refuses a publish whose cell lock another process holds,
/// as a storage error naming the lock.
fn held_lock(message: &str) -> bool {
    message.contains(".lock held") || message.contains("Lock error")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[dialog_common::test]
    fn it_keeps_branch_names_apart_and_inside_the_queue() {
        let root = Path::new("/r");
        assert_eq!(lock_path(root, "main"), Path::new("/r/queue/main.lock"));
        assert_ne!(lock_path(root, "a/b"), lock_path(root, "a%2Fb"));
        assert_eq!(
            lock_path(root, "../x").parent(),
            Some(Path::new("/r/queue"))
        );
        assert_eq!(
            lock_path(root, "tonk/meta").parent(),
            Some(Path::new("/r/queue"))
        );
        assert_eq!(
            repository_lock_path(root, "did:key:z6Mk", "account-1"),
            Path::new("/r/queue/did%3Akey%3Az6Mk/account-1.lock")
        );
    }

    #[dialog_common::test]
    async fn it_declines_a_turn_another_task_holds() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let held = tokio::spawn({
            let root = root.clone();
            async move { take(&root, "main").await.unwrap() }
        })
        .await
        .unwrap();
        let declined = tokio::spawn({
            let root = root.clone();
            async move { try_take(&root, "main").unwrap().is_none() }
        })
        .await
        .unwrap();
        assert!(declined, "a turn another task holds is not taken");
        drop(held);
        let taken = tokio::spawn(async move { try_take(&root, "main").unwrap().is_some() })
            .await
            .unwrap();
        assert!(taken, "a free turn is taken");
    }

    #[dialog_common::test]
    async fn it_shares_a_turn_within_a_task() {
        let dir = tempfile::tempdir().unwrap();
        let first = take(dir.path(), "main").await.unwrap();
        // Would block forever if the second take locked the file again.
        let second = tokio::time::timeout(Duration::from_secs(5), take(dir.path(), "main"))
            .await
            .expect("a re-entrant take does not wait")
            .unwrap();
        drop(first);
        drop(second);
        // Released everywhere: the next take locks the file afresh.
        let third = tokio::time::timeout(Duration::from_secs(5), take(dir.path(), "main"))
            .await
            .expect("a released turn is free")
            .unwrap();
        drop(third);
    }

    #[dialog_common::test]
    async fn it_orders_tasks_within_a_process() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let first = take(&root, "main").await.unwrap();
        let waiting = tokio::spawn({
            let root = root.clone();
            async move { take(&root, "main").await.map(drop) }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished(), "another task waits its turn");
        drop(first);
        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("a released turn passes to the waiting task")
            .unwrap()
            .unwrap();
    }

    #[dialog_common::test]
    async fn it_does_not_hold_up_another_branch() {
        let dir = tempfile::tempdir().unwrap();
        let _main = take(dir.path(), "main").await.unwrap();
        let started = Instant::now();
        let _other = take(dir.path(), "other").await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[dialog_common::test]
    fn it_blocks_another_holder_until_released() {
        let dir = tempfile::tempdir().unwrap();
        let path = lock_path(dir.path(), "main");
        let held = lock(&path).unwrap();
        // A second open file description stands in for another process.
        let other = OpenOptions::new().write(true).open(&path).unwrap();
        assert!(other.try_lock().is_err(), "a held turn is exclusive");
        drop(held);
        assert!(other.try_lock().is_ok(), "a released turn is free");
    }

    #[dialog_common::test]
    fn it_backs_off_from_2_to_128_ms() {
        assert_eq!(backoff(1), Duration::from_millis(2));
        assert_eq!(backoff(3), Duration::from_millis(8));
        assert_eq!(backoff(30), Duration::from_millis(128));
    }
}
