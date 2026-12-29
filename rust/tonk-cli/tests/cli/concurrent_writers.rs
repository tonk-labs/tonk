//! DATA-14: several `tonk` processes writing to one replica at once: each eval waits
//! for its branch's turn instead of failing when another moved the head, a
//! long eval lands against back-to-back short ones, and every committed
//! revision stays a checkout target. Spawns the real binary, since the queue
//! orders processes, not tasks.
//!
//! The same writers run through the daemon, where every command is a task
//! of one process, and the daemon's lifecycle is pinned here: space commands
//! go through it by default with the client's streams and working
//! directory, it leaves when idle unless leased, and a newer build takes
//! over from it.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn tonk_bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_tonk")
        .map(Into::into)
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_tonk").into())
}

/// A space of its own under a temporary directory, with one concept, and a
/// runtime directory of its own for its daemon.
struct Space {
    dir: tempfile::TempDir,
    runtime: tempfile::TempDir,
    /// `TONK_DAEMON`, or unset.
    daemon: Option<&'static str>,
    idle: &'static str,
    bin: PathBuf,
}

impl Space {
    /// A space whose commands run in-process, each opening the space.
    fn new() -> Self {
        Self::with(Some("0"), "5")
    }

    /// A space whose commands go through the daemon, as by default.
    fn served() -> Self {
        Self::with(None, "5")
    }

    fn with(daemon: Option<&'static str>, idle: &'static str) -> Self {
        let space = Self {
            dir: tempfile::tempdir().expect("temporary directory"),
            // Short, under /tmp: a socket path must fit `sockaddr_un`.
            runtime: tempfile::Builder::new()
                .prefix("tr")
                .tempdir_in("/tmp")
                .expect("runtime directory"),
            daemon,
            idle,
            bin: tonk_bin(),
        };
        let site = space.dir.path().join("site");
        space.ok(&["space", "new", "bench", "--site", site.to_str().unwrap()]);
        space.ok(&[
            "concept",
            "add",
            "note",
            "--description",
            "A note",
            "--field",
            "title:text:one",
        ]);
        space
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    fn command(&self, args: &[&str]) -> Command {
        let state = self.state();
        std::fs::create_dir_all(&state).unwrap();
        let mut command = Command::new(&self.bin);
        command
            .args(args)
            .env("HOME", self.dir.path())
            // The stack a command has is its own to say, and not the shell's.
            .env_remove("RUST_MIN_STACK")
            .env("TONK_SPACES_STATE", &state)
            .env("TONK_TELEMETRY_STATE", &state)
            .env("TONK_UPDATE_STATE", &state)
            .env("TONK_RUNTIME_DIR", self.runtime.path().join("run"))
            .env("DO_NOT_TRACK", "1")
            .env_remove("TONK_TELEMETRY")
            .env("TONK_NO_UPDATE_CHECK", "1")
            .env("TONK_NO_SYNC", "1")
            .env("TONK_DAEMON_IDLE_SECS", self.idle)
            .env("TONK_SPACE", "bench")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match self.daemon {
            Some(value) => command.env("TONK_DAEMON", value),
            None => command.env_remove("TONK_DAEMON"),
        };
        command
    }

    fn ok(&self, args: &[&str]) -> Output {
        let output = self.command(args).output().expect("tonk runs");
        assert!(
            output.status.success(),
            "tonk {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    fn spawn_note(&self, title: &str) -> Child {
        self.command(&["eval", "-c", &note(title)])
            .spawn()
            .expect("tonk runs")
    }

    fn titles(&self) -> String {
        String::from_utf8(
            self.ok(&["eval", "-c", "(select (?n :note/title ?title))"])
                .stdout,
        )
        .unwrap()
    }

    /// Every revision `tonk log` lists, as `<edition>@<origin>`.
    fn revisions(&self) -> Vec<String> {
        String::from_utf8(self.ok(&["log"]).stdout)
            .unwrap()
            .lines()
            .skip(1)
            .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
            .collect()
    }

    /// The revisions retained for checkout, by version.
    fn retained(&self) -> Vec<String> {
        let index = self
            .dir
            .path()
            .join("site/main/memory/tonk/revisions/version");
        list(&index)
    }

    /// The running daemon's state, or `None` when none runs.
    fn status(&self) -> Option<serde_json::Value> {
        let output = self.ok(&["daemon", "status"]);
        let text = String::from_utf8(output.stdout).unwrap();
        (!text.trim().is_empty()).then(|| serde_json::from_str(&text).expect("status is JSON"))
    }

    fn served_count(&self) -> u64 {
        self.status()
            .and_then(|status| status["served"].as_u64())
            .unwrap_or(0)
    }

    /// Wait until `done` holds, or panic with `what`.
    fn wait_for(&self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Space {
    fn drop(&mut self) {
        // Leave no daemon behind.
        let _ = self.command(&["daemon", "stop"]).output();
    }
}

fn list(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| !name.ends_with(".lock"))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// A note of its own for each title.
fn note(title: &str) -> String {
    let own = title.replace(' ', "-");
    format!("(assert (note:{own} :note/title \"{title}\"))")
}

#[test]
fn it_lands_every_concurrent_eval() {
    lands_every_concurrent_eval(&Space::new());
}

/// The same writers through the space's daemon: every request reaches one
/// process, where a branch's turn is shared by its tasks, so they land only
/// if the daemon orders its own writes.
#[test]
fn it_lands_every_concurrent_eval_through_the_daemon() {
    let space = Space::served();
    lands_every_concurrent_eval(&space);
    assert!(
        space.served_count() >= 8,
        "the writers went through the daemon: {:?}",
        space.status()
    );
}

fn lands_every_concurrent_eval(space: &Space) {
    const WRITERS: usize = 8;
    let writers: Vec<Child> = (0..WRITERS)
        .map(|i| space.spawn_note(&format!("writer {i}")))
        .collect();
    for (i, writer) in writers.into_iter().enumerate() {
        let output = writer.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "writer {i} failed: {stderr}");
        assert!(
            !stderr.contains("could not retain"),
            "writer {i} warned: {stderr}"
        );
    }
    let titles = space.titles();
    for i in 0..WRITERS {
        assert!(
            titles.contains(&format!("\"writer {i}\"")),
            "writer {i} is missing from {titles}"
        );
    }
    // Every revision the writers committed can be checked out again.
    let retained = space.retained();
    for revision in space.revisions() {
        assert!(
            retained.contains(&revision),
            "{revision} is not retained: {retained:?}"
        );
    }
}

#[test]
fn it_lands_a_long_eval_against_back_to_back_short_ones() {
    lands_a_long_eval_against_back_to_back_short_ones(Space::new(), 200, 4);
}

/// Through the daemon every writer is a task of one process, where the
/// branch's turn is shared; without the daemon ordering its own writes, the
/// long eval loses to the short ones on every one of its tries.
#[test]
fn it_lands_a_long_eval_against_short_ones_through_the_daemon() {
    lands_a_long_eval_against_back_to_back_short_ones(Space::served(), 500, 8);
}

fn lands_a_long_eval_against_back_to_back_short_ones(space: Space, notes: usize, writers: usize) {
    let space = Arc::new(space);
    let long: String = (0..notes)
        .map(|i| format!("(assert (note:b{i} :note/title \"big {i}\"))"))
        .collect();
    let done = Arc::new(AtomicBool::new(false));
    let short: Vec<_> = (0..writers)
        .map(|s| {
            let space = space.clone();
            let done = done.clone();
            std::thread::spawn(move || {
                let mut failed = Vec::new();
                let mut n = 0;
                while !done.load(Ordering::SeqCst) {
                    n += 1;
                    let output = space
                        .spawn_note(&format!("small {s} {n}"))
                        .wait_with_output()
                        .unwrap();
                    if !output.status.success() {
                        failed.push(String::from_utf8_lossy(&output.stderr).into_owned());
                    }
                }
                (n, failed)
            })
        })
        .collect();
    // Let the short writers get going before the long one starts.
    std::thread::sleep(std::time::Duration::from_millis(300));
    let output = space.command(&["eval", "-c", &long]).output().unwrap();
    done.store(true, Ordering::SeqCst);
    assert!(
        output.status.success(),
        "the long eval failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for writer in short {
        let (runs, failed) = writer.join().unwrap();
        assert!(runs > 0);
        assert!(failed.is_empty(), "short writes failed: {failed:?}");
    }
    assert!(space.titles().contains(&format!("\"big {}\"", notes - 1)));
}

#[test]
fn it_runs_space_commands_through_the_daemon_by_default() {
    let space = Space::served();
    let before = space.served_count();
    // Reads and writes, inline, from a file relative to the client's
    // working directory, and from stdin.
    space.ok(&["eval", "-c", &note("inline")]);
    let work = space.dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("doc.clj"), note("from a file")).unwrap();
    let from_file = space
        .command(&["eval", "doc.clj"])
        .current_dir(&work)
        .output()
        .unwrap();
    assert!(
        from_file.status.success(),
        "{}",
        String::from_utf8_lossy(&from_file.stderr)
    );
    let mut piped = space
        .command(&["eval"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    piped
        .stdin
        .take()
        .unwrap()
        .write_all(note("from stdin").as_bytes())
        .unwrap();
    let piped = piped.wait_with_output().unwrap();
    assert!(
        piped.status.success(),
        "{}",
        String::from_utf8_lossy(&piped.stderr)
    );
    space.ok(&["show", "note"]);
    let titles = space.titles();
    for title in ["inline", "from a file", "from stdin"] {
        assert!(titles.contains(title), "{title} is missing from {titles}");
    }
    // A failing command's stderr and exit code reach the client.
    let failed = space.command(&["eval", "-c", "bad: ["]).output().unwrap();
    assert_eq!(failed.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&failed.stderr).contains("<inline>"));
    // What the daemon writes outside any command has a place to be read.
    let log = String::from_utf8(space.ok(&["daemon", "log"]).stdout).unwrap();
    assert!(log.contains("started"), "{log}");
    assert_eq!(
        space.served_count() - before,
        6,
        "every space command went through the daemon: {:?}",
        space.status()
    );
}

#[test]
fn it_runs_commands_here_when_the_daemon_is_off() {
    let space = Space::new();
    space.ok(&["eval", "-c", &note("here")]);
    assert!(space.status().is_none(), "no daemon was started");
    assert!(space.titles().contains("here"));
}

#[test]
fn it_leaves_when_idle_unless_leased() {
    let space = Space::with(None, "0.5");
    space.ok(&["eval", "-c", &note("first")]);
    assert!(space.status().is_some());
    space.wait_for("the idle daemon to leave", |space| space.status().is_none());

    let mut lease = space.command(&["daemon", "lease"]).spawn().unwrap();
    space.wait_for("the lease", |space| {
        space
            .status()
            .is_some_and(|status| status["leases"].as_u64() == Some(1))
    });
    std::thread::sleep(Duration::from_millis(1500));
    assert!(space.status().is_some(), "a leased daemon stays up");
    lease.kill().unwrap();
    let _ = lease.wait();
    space.wait_for("the daemon to leave once the lease ends", |space| {
        space.status().is_none()
    });
}

#[test]
fn it_hands_over_to_a_daemon_of_a_newer_build() {
    let mut space = Space::served();
    space.ok(&["eval", "-c", &note("old build")]);
    let old = space.status().expect("a daemon runs")["pid"].clone();
    // A copy installed later is another build.
    let newer = space.runtime.path().join("tonk");
    std::thread::sleep(Duration::from_millis(20));
    std::fs::copy(tonk_bin(), &newer).unwrap();
    // Another test's fork may hold the new file open for writing until it
    // execs; until then running it fails with "text file busy".
    let deadline = Instant::now() + Duration::from_secs(10);
    while Command::new(&newer).arg("--version").output().is_err() {
        assert!(Instant::now() < deadline, "the copied binary runs");
        std::thread::sleep(Duration::from_millis(20));
    }
    space.bin = newer;
    space.ok(&["eval", "-c", &note("new build")]);
    let new = space.status().expect("a daemon runs")["pid"].clone();
    assert_ne!(old, new, "the newer build runs a daemon of its own");
    assert!(space.titles().contains("old build"));
}
