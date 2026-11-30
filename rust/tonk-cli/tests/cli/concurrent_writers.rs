//! DATA-14: several `tonk` processes writing to one replica at once: each eval waits
//! for its branch's turn instead of failing when another moved the head, a
//! long eval lands against back-to-back short ones, and every committed
//! revision stays a checkout target. Spawns the real binary, since the queue
//! orders processes, not tasks.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn tonk_bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_tonk")
        .map(Into::into)
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_tonk").into())
}

/// A space of its own under a temporary directory, with one concept.
struct Space {
    dir: tempfile::TempDir,
}

impl Space {
    fn new() -> Self {
        let space = Self {
            dir: tempfile::tempdir().expect("temporary directory"),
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
        let mut command = Command::new(tonk_bin());
        command
            .args(args)
            .env("HOME", self.dir.path())
            .env("TONK_SPACES_STATE", &state)
            .env("TONK_TELEMETRY_STATE", &state)
            .env("TONK_UPDATE_STATE", &state)
            .env("DO_NOT_TRACK", "1")
            .env_remove("TONK_TELEMETRY")
            .env("TONK_NO_UPDATE_CHECK", "1")
            .env("TONK_NO_SYNC", "1")
            .env("TONK_SPACE", "bench")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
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
            self.ok(&["eval", "-c", "note:\n  this: ?n\n  title: ?title"])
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

fn note(title: &str) -> String {
    format!("note!: &n\n  title: \"{title}\"")
}

#[test]
fn it_lands_every_concurrent_eval() {
    const WRITERS: usize = 8;
    let space = Space::new();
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
    const NOTES: usize = 200;
    const WRITERS: usize = 4;
    let space = Arc::new(Space::new());
    let long: String = (0..NOTES)
        .map(|i| format!("note!: &b{i}\n  title: \"big {i}\"\n"))
        .collect();
    let done = Arc::new(AtomicBool::new(false));
    let short: Vec<_> = (0..WRITERS)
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
    assert!(space.titles().contains(&format!("\"big {}\"", NOTES - 1)));
}
