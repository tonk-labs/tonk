//! Auto-sync — pull-before / push-after around `tonk eval`.
//!
//! When an upstream is configured, a mutating `eval` pulls the
//! upstream in before evaluating (so the write lands on top of the
//! latest shared state) and pushes the resulting commit back out
//! after. This makes data reach the remote without anyone running
//! `tonk push` by hand.
//!
//! In the daemon, sync runs beside the commands instead of inside them
//! ([`Worker`]): a write returns once it is committed locally, its push is
//! queued and goes out when writers fall quiet (or within
//! [`PUSH_DELAY`] while they don't), and the upstream is pulled in the
//! background. A pull fetches and rebases with no turn held and takes the
//! branch's turn only to swap the head ([`crate::sync::pull`]).
//!
//! Escape hatch: `--no-sync` on the command, or the `TONK_NO_SYNC`
//! environment variable. A branch with no upstream is a silent skip
//! (tonk's pre-auto-sync behavior). Sync failures are warnings on
//! stderr — the local write is already committed, so the command
//! still succeeds and the user can recover with the manual
//! `tonk pull` / `tonk push` flow.

use crate::eval::{self, Options, Outcome, Source};
use crate::site::TonkSite;
use crate::sync::{self, SyncError};

/// Environment variable that opts a tonk invocation out of
/// auto-sync, mirroring the `--no-sync` flag.
pub const NO_SYNC_ENV: &str = "TONK_NO_SYNC";

/// Whether auto-sync should run for this invocation.
///
/// Off when `--no-sync` was passed (`no_sync_flag`) or when
/// [`NO_SYNC_ENV`] is set to a value other than empty / `0` /
/// `false` / `no`.
pub fn enabled(no_sync_flag: bool) -> bool {
    !no_sync_flag && !env_value_opts_out(crate::invocation::var(NO_SYNC_ENV).ok().as_deref())
}

/// Whether an opt-out environment variable's value actually opts out.
/// Empty, `0`, `false` and `no` mean "leave it on"; anything else
/// (including the bare `=1` everyone reaches for) means "turn it off".
///
/// Pure so the truthiness rule is testable without mutating the
/// process environment. Shared by every `TONK_NO_*` switch so they
/// all read the same way.
pub(crate) fn env_value_opts_out(value: Option<&str>) -> bool {
    match value {
        Some(raw) => !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no"
        ),
        None => false,
    }
}

/// One local write's optional remote-sync lifecycle.
///
/// [`begin`](Self::begin) completes warning-only pull-before work. The caller
/// then performs and, when relevant, reports its local commit before
/// [`finish`](Self::finish) begins push-after. Keeping that ordering in the
/// type prevents a remote wait from hiding a durable local receipt.
pub struct WriteSession<'a> {
    site: &'a TonkSite,
    enabled: bool,
}

impl<'a> WriteSession<'a> {
    /// Begin a write session, performing best-effort pull-before when enabled.
    pub async fn begin(site: &'a TonkSite, enabled: bool) -> Self {
        if enabled {
            match Worker::current() {
                Some(worker) if worker.begin(site) => {}
                _ => pull_before(site).await,
            }
        }
        Self { site, enabled }
    }

    /// Finish a write after its local outcome has been made observable.
    ///
    /// A non-committing eval (including dry-run) skips both push and account
    /// directory work. Failures are retained in [`SyncReport`] so the caller
    /// can name the durable local action accurately.
    pub async fn finish(self, committed: bool) -> SyncReport {
        if self.enabled
            && let Some(worker) = Worker::current()
        {
            worker.end(self.site);
        }
        if !committed {
            return SyncReport::default();
        }

        let (push_status, push) = match (self.enabled, Worker::current()) {
            (true, Some(worker)) => match worker.queue_push(self.site) {
                Some(queued) => queued,
                None => push_after(self.site).await,
            },
            (true, None) => push_after(self.site).await,
            (false, _) => ("disabled", None),
        };
        let account_directory = crate::account_spaces::record_current(self.site)
            .await
            .err()
            .map(|error| format!("{error:#}"));
        SyncReport {
            push,
            push_status,
            account_directory,
        }
    }
}

/// Best-effort work that settled after a durable local commit.
#[derive(Debug)]
pub struct SyncReport {
    push: Option<SyncError>,
    push_status: &'static str,
    account_directory: Option<String>,
}

impl Default for SyncReport {
    fn default() -> Self {
        Self {
            push: None,
            push_status: "not-committed",
            account_directory: None,
        }
    }
}

impl SyncReport {
    /// Remote delivery is distinct from local commit and read-back verification.
    pub fn receipt(&self) -> serde_json::Value {
        serde_json::json!({
            "push": self.push_status,
            "pushError": self.push.as_ref().map(ToString::to_string),
            "accountDirectoryError": self.account_directory,
        })
    }

    /// Render recovery for an eval whose receipt is already on stdout.
    ///
    /// Repeating asserted notation can create a second non-idempotent write,
    /// so recovery only retries remote delivery of the recorded revision.
    pub fn warn_eval(&self) {
        eprint!("{}", self.eval_warnings());
    }

    /// What [`Self::warn_eval`] prints, for a caller that relays stderr.
    pub fn eval_warnings(&self) -> String {
        let mut out = String::new();
        if let Some(error @ SyncError::NewerFormat) = &self.push {
            out.push_str(&format!(
                "warning: local eval was saved, but not sent: {error}\n\
                 do not repeat the eval\n"
            ));
        } else if let Some(error) = &self.push {
            out.push_str(&format!(
                "warning: local eval was saved, but auto-sync push failed: {error}\n"
            ));
            out.push_str(
                "do not repeat the eval; inspect the saved revision with `tonk status`, \
                 then retry only remote delivery with `tonk push`\n",
            );
        }
        if let Some(error) = &self.account_directory {
            out.push_str(&format!(
                "warning: local eval was saved, but the account directory update failed: {error}\n"
            ));
        }
        out
    }

    /// Render recovery for a non-eval write after its local commit.
    pub fn warn_write(&self) {
        if let Some(error @ SyncError::NewerFormat) = &self.push {
            eprintln!("warning: the local write was saved, but not sent: {error}");
        } else if let Some(error) = &self.push {
            eprintln!(
                "warning: the local write was saved, but auto-sync push failed: {error}; \
                 inspect with `tonk status`, then retry remote delivery with `tonk push`"
            );
        }
        if let Some(error) = &self.account_directory {
            eprintln!("warning: account directory update failed: {error}");
        }
    }
}

/// Evaluate `source` against `site`, syncing around the write when
/// `sync` is on.
///
/// Pull-before brings the local branch up to date; push-after sends
/// the new commit back. Both are no-ops when no upstream is
/// configured. The eval result is returned unchanged — sync wraps
/// it without altering success or output.
pub async fn run_eval(
    site: &TonkSite,
    source: Source,
    options: Options,
    sync: bool,
) -> Result<Outcome, eval::EvalError> {
    let (outcome, report) = run_eval_with_report(site, source, options, sync).await?;
    report.warn_eval();
    Ok(outcome)
}

/// As `run_eval`, retaining remote delivery status for structured write receipts.
pub async fn run_eval_with_report(
    site: &TonkSite,
    source: Source,
    options: Options,
    sync: bool,
) -> Result<(Outcome, SyncReport), eval::EvalError> {
    let session = WriteSession::begin(site, sync).await;
    let outcome = eval::run_against_site(site, source, options).await?;
    let report = session.finish(outcome.committed).await;
    Ok((outcome, report))
}

/// Sync around any committing write, not just an eval.
///
/// [`run_eval`] wraps the one write path that had this from the start.
/// `blob add` commits its metadata transaction the same way and wants the
/// same wrapping, so the pull / push / record-in-the-account-directory
/// sequence lives here rather than being copied.
///
/// `write` is a future rather than a closure so it can borrow `site`
/// alongside the pull that precedes it; it is created before the pull but
/// only polled after it, so the write still sees the pulled branch.
pub async fn around_commit<T, E>(
    site: &TonkSite,
    sync: bool,
    write: impl std::future::Future<Output = Result<T, E>>,
) -> Result<T, E> {
    let session = WriteSession::begin(site, sync).await;
    let outcome = write.await?;
    session.finish(true).await.warn_write();
    Ok(outcome)
}

/// Pull the upstream into the local branch before a write. A
/// missing upstream is a silent skip; any other failure is a
/// warning — the command proceeds either way.
async fn pull_before(site: &TonkSite) {
    match sync::pull(site).await {
        Ok(_) | Err(SyncError::UpstreamNotConfigured { .. }) => {}
        Err(err) => warn("pull", &err),
    }
}

/// Push attempts after a write before giving up on an upstream that
/// keeps moving.
pub const PUSH_ATTEMPTS: u32 = 5;

/// Push the local branch to its upstream after a write. A missing
/// upstream is a silent skip; any other failure is a warning — the
/// local write is already committed.
///
/// Another writer may have moved the upstream since the pull before
/// the write. The push is then refused as a non-fast-forward, so this
/// pulls, merging both sides' facts, and pushes again, up to
/// [`PUSH_ATTEMPTS`] times.
async fn push_after(site: &TonkSite) -> (&'static str, Option<SyncError>) {
    let mut attempt = 1;
    loop {
        match sync::push(site).await {
            Ok(_) => return ("pushed", None),
            Err(SyncError::UpstreamNotConfigured { .. }) => return ("no-upstream", None),
            Err(SyncError::NonFastForward) if attempt < PUSH_ATTEMPTS => {
                attempt += 1;
                if let Err(error) = sync::pull(site).await {
                    return ("failed", Some(error));
                }
            }
            Err(error) => return ("failed", Some(error)),
        }
    }
}

fn warn(op: &str, err: &SyncError) {
    eprintln!("warning: auto-sync {op} failed: {err}");
}

/// How long writers must have been quiet before a queued push goes out,
/// so a burst of writes goes up as one push.
pub const PUSH_SETTLE: std::time::Duration = std::time::Duration::from_millis(25);
/// The longest a queued push waits for writers to fall quiet: under
/// continuous writes, pushes interleave with them.
pub const PUSH_DELAY: std::time::Duration = std::time::Duration::from_secs(1);
/// How long a pull stays fresh: a command that syncs asks for one when the
/// last is older.
pub const PULL_FRESH: std::time::Duration = std::time::Duration::from_secs(5);
/// How long after a failure the worker tries again.
const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

static WORKER: std::sync::OnceLock<std::sync::Arc<Worker>> = std::sync::OnceLock::new();

/// One space's sync state in the daemon.
struct Entry {
    site: std::sync::Arc<TonkSite>,
    /// Commands writing to it now.
    writing: usize,
    /// When the last write ended.
    last_write: std::time::Instant,
    /// When a push was first queued and not yet sent.
    push_since: Option<std::time::Instant>,
    /// A pull was asked for.
    pull_wanted: bool,
    last_pull: Option<std::time::Instant>,
    /// Nothing is tried before this, after a failure.
    retry_at: Option<std::time::Instant>,
    /// The upstream holds a head only a newer version of tonk reads: no
    /// background push or pull is tried, since every one would be refused
    /// alike. What was queued stays queued for after the update.
    outdated: bool,
    /// A failure not yet told to a command against this space.
    failure: Option<String>,
    /// The working directory and environment of the last command that
    /// synced this space: its remote deadline and settings govern the
    /// work it left behind.
    environment: Environment,
}

/// The daemon's sync: queued pushes and background pulls for every space
/// its commands sync, run beside the commands.
pub struct Worker {
    entries: std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, Entry>>,
    wake: tokio::sync::Notify,
    running: std::sync::atomic::AtomicUsize,
    /// The space whose job runs now.
    active: std::sync::Mutex<Option<std::path::PathBuf>>,
}

impl Worker {
    /// The worker of the daemon this command runs in, if it does.
    fn current() -> Option<std::sync::Arc<Worker>> {
        if !crate::invocation::is_remote() {
            return None;
        }
        WORKER.get().cloned()
    }

    fn with_entry<R>(&self, site: &TonkSite, f: impl FnOnce(&mut Entry) -> R) -> Option<R> {
        let mut entries = self.entries.lock().expect("sync entries");
        if !entries.contains_key(&site.root) {
            let shared = crate::daemon::sites::find(&site.root)?;
            entries.insert(
                site.root.clone(),
                Entry {
                    site: shared,
                    writing: 0,
                    last_write: std::time::Instant::now(),
                    push_since: None,
                    pull_wanted: false,
                    last_pull: None,
                    retry_at: None,
                    outdated: false,
                    failure: None,
                    environment: None,
                },
            );
        }
        entries.get_mut(&site.root).map(f)
    }

    /// A command that syncs starts against `site`: tell it of a failure
    /// the worker met since the last one, and pull if the last pull is
    /// stale.
    fn begin(&self, site: &TonkSite) -> bool {
        let failure = self.with_entry(site, |entry| {
            entry.writing += 1;
            entry.environment = crate::invocation::environment();
            if entry.last_pull.is_none_or(|at| at.elapsed() >= PULL_FRESH) {
                entry.pull_wanted = true;
            }
            // Said to every command, not once: until the update nothing
            // this one writes is sent.
            if entry.outdated {
                return Some(Told::Outdated);
            }
            entry.failure.take().map(Told::Failed)
        });
        if let Some(Some(Told::Outdated)) = &failure {
            eprintln!("warning: {}", SyncError::NewerFormat);
        }
        if let Some(Some(Told::Failed(failure))) = &failure {
            eprintln!(
                "warning: background sync failed: {failure}; local writes are saved. \
                 Inspect with `tonk status`, then retry with `tonk push`."
            );
        }
        self.wake.notify_one();
        failure.is_some()
    }

    fn end(&self, site: &TonkSite) {
        self.with_entry(site, |entry| {
            entry.writing = entry.writing.saturating_sub(1);
            entry.last_write = std::time::Instant::now();
        });
        self.wake.notify_one();
    }

    /// Queue a push of `site`'s committed head.
    /// `None` for a space the daemon does not keep open (one bound to a
    /// connection): nothing would push it later, so the command does.
    fn queue_push(&self, site: &TonkSite) -> Option<(&'static str, Option<SyncError>)> {
        self.with_entry(site, |entry| {
            entry.push_since.get_or_insert_with(std::time::Instant::now);
        })?;
        self.wake.notify_one();
        Some(("queued", None))
    }

    /// The next piece of work that is due, if any.
    fn due(&self) -> Option<(std::sync::Arc<TonkSite>, Job, Environment)> {
        let now = std::time::Instant::now();
        let entries = self.entries.lock().expect("sync entries");
        for (root, entry) in entries.iter() {
            if entry.outdated || entry.retry_at.is_some_and(|at| now < at) {
                continue;
            }
            if let Some(since) = entry.push_since {
                let quiet = entry.writing == 0 && entry.last_write.elapsed() >= PUSH_SETTLE;
                if quiet || since.elapsed() >= PUSH_DELAY {
                    return Some((
                        entry.site.clone(),
                        Job::Push(root.clone()),
                        entry.environment.clone(),
                    ));
                }
            }
            if entry.pull_wanted {
                return Some((
                    entry.site.clone(),
                    Job::Pull(root.clone()),
                    entry.environment.clone(),
                ));
            }
        }
        None
    }

    async fn work(&self, site: &TonkSite, job: Job) {
        self.running
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *self.active.lock().expect("sync active") = Some(site.root.clone());
        let mut outdated = false;
        let failure = match &job {
            Job::Push(root) => {
                // Pushes what is committed now: writes after this one are
                // queued again.
                self.with_root(root, |entry| entry.push_since = None);
                if let Ok(session) = site.branch().await {
                    let _ = sync::refresh_unless_writing(site, session.handle()).await;
                }
                match push_after(site).await {
                    (_, None) => None,
                    (_, Some(error)) => {
                        outdated = matches!(error, SyncError::NewerFormat);
                        self.with_root(root, |entry| {
                            entry.push_since.get_or_insert_with(std::time::Instant::now);
                        });
                        Some(format!("push: {error}"))
                    }
                }
            }
            Job::Pull(root) => {
                self.with_root(root, |entry| {
                    entry.pull_wanted = false;
                    entry.last_pull = Some(std::time::Instant::now());
                });
                match sync::pull(site).await {
                    Ok(_) | Err(SyncError::UpstreamNotConfigured { .. }) => None,
                    Err(error) => {
                        outdated = matches!(error, SyncError::NewerFormat);
                        Some(format!("pull: {error}"))
                    }
                }
            }
        };
        let root = match &job {
            Job::Push(root) | Job::Pull(root) => root,
        };
        self.with_root(root, |entry| {
            entry.outdated = outdated;
            entry.retry_at = failure
                .is_some()
                .then(|| std::time::Instant::now() + RETRY_AFTER);
            if failure.is_some() {
                entry.failure = failure;
            }
        });
        *self.active.lock().expect("sync active") = None;
        self.running
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }

    fn with_root(&self, root: &std::path::Path, f: impl FnOnce(&mut Entry)) {
        if let Some(entry) = self.entries.lock().expect("sync entries").get_mut(root) {
            f(entry);
        }
    }

    /// Run due work, one piece at a time, until the daemon stops.
    async fn work_forever(&self) {
        loop {
            match self.due() {
                Some((site, job, Some((cwd, env)))) => {
                    match crate::invocation::Invocation::detached(cwd, env) {
                        Ok(invocation) => invocation.scope(self.work(&site, job)).await,
                        Err(_) => self.work(&site, job).await,
                    }
                }
                Some((site, job, None)) => self.work(&site, job).await,
                None => {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_millis(20),
                        self.wake.notified(),
                    )
                    .await;
                }
            }
        }
    }
}

type Environment = Option<(
    std::path::PathBuf,
    std::collections::HashMap<std::ffi::OsString, std::ffi::OsString>,
)>;

/// What a command is told of the background sync before it.
enum Told {
    Failed(String),
    Outdated,
}

enum Job {
    Push(std::path::PathBuf),
    Pull(std::path::PathBuf),
}

/// `tonk push`: push the site's branch now and report the outcome. In the
/// daemon it first waits for a background job on the space to end, and
/// takes over whatever push was queued, so the outcome covers every write
/// committed before it; a push that fails is queued again.
pub async fn push_now(site: &TonkSite) -> Result<sync::SyncOutcome, SyncError> {
    let Some(worker) = Worker::current() else {
        return sync::push(site).await;
    };
    while worker.active.lock().expect("sync active").as_deref() == Some(site.root.as_path()) {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let was_queued = worker
        .with_entry(site, |entry| {
            entry.failure = None;
            entry.push_since.take().is_some()
        })
        .unwrap_or(false);
    if let Ok(session) = site.branch().await {
        let _ = sync::refresh_shared(site, session.handle()).await;
    }
    let pushed = sync::push(site).await;
    worker.with_entry(site, |entry| {
        entry.outdated = matches!(pushed, Err(SyncError::NewerFormat));
    });
    if pushed.is_err() && was_queued {
        worker.with_entry(site, |entry| {
            entry.push_since.get_or_insert_with(std::time::Instant::now);
        });
    }
    pushed
}

/// The sync work a daemon carries on between commands (see
/// [`crate::daemon::Background`]).
pub fn background() -> std::sync::Arc<dyn crate::daemon::Background> {
    WORKER
        .get_or_init(|| {
            std::sync::Arc::new(Worker {
                entries: Default::default(),
                wake: tokio::sync::Notify::new(),
                running: std::sync::atomic::AtomicUsize::new(0),
                active: std::sync::Mutex::new(None),
            })
        })
        .clone()
}

impl crate::daemon::Background for Worker {
    fn run(&self) -> std::pin::Pin<Box<dyn Future<Output = ()> + '_>> {
        Box::pin(self.work_forever())
    }

    fn pending(&self) -> bool {
        // A push that failed waits for its retry, but does not keep an
        // idle daemon up: the exit flush tries it once more.
        self.running.load(std::sync::atomic::Ordering::SeqCst) > 0
            || self
                .entries
                .lock()
                .expect("sync entries")
                .values()
                .any(|entry| entry.push_since.is_some() && entry.retry_at.is_none())
    }

    fn flush(&self) -> std::pin::Pin<Box<dyn Future<Output = ()> + '_>> {
        Box::pin(async move {
            let queued: Vec<_> = self
                .entries
                .lock()
                .expect("sync entries")
                .values()
                .filter(|entry| entry.push_since.is_some())
                .map(|entry| (entry.site.clone(), entry.environment.clone()))
                .collect();
            for (site, environment) in queued {
                match environment
                    .and_then(|(cwd, env)| crate::invocation::Invocation::detached(cwd, env).ok())
                {
                    Some(invocation) => {
                        let _ = invocation.scope(push_after(&site)).await;
                    }
                    None => {
                        let _ = push_after(&site).await;
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "wasm32")]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test_configure!(run_in_browser);

    #[dialog_common::test]
    fn it_treats_an_absent_env_value_as_opt_in() {
        assert!(!env_value_opts_out(None));
    }

    #[dialog_common::test]
    fn it_treats_falsey_env_values_as_opt_in() {
        assert!(!env_value_opts_out(Some("")));
        assert!(!env_value_opts_out(Some("0")));
        assert!(!env_value_opts_out(Some("false")));
        assert!(!env_value_opts_out(Some("no")));
        assert!(!env_value_opts_out(Some("  FALSE  ")));
    }

    #[dialog_common::test]
    fn it_treats_other_env_values_as_opt_out() {
        assert!(env_value_opts_out(Some("1")));
        assert!(env_value_opts_out(Some("true")));
        assert!(env_value_opts_out(Some("yes")));
    }

    #[dialog_common::test]
    fn it_disables_auto_sync_when_the_flag_is_set() {
        // The flag forces off regardless of the environment.
        assert!(!enabled(true));
    }
}
