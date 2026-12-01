//! The idle grace of each worker: how long it stays idle before the daemon
//! stops it. See PDD007, "When a Worker Stops".
//!
//! The grace adapts to each key. A worker gets [`BASE`]. When the daemon
//! starts the worker of a key again within [`WINDOW`] of the time that the
//! worker before it stopped when idle, the stop came too soon: the new worker
//! gets twice the grace of the one before, up to [`MOST`]. A start after a
//! longer pause gets [`BASE`] again. So a space that `sync` wakes often, or
//! that a person queries again and again, stays awake, and pays one cold
//! start, while a space that wakes once in a while costs its memory for
//! [`BASE`] alone.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The grace of a worker whose key has not woken again soon.
pub const BASE: Duration = Duration::from_secs(5);

/// The longest grace.
pub const MOST: Duration = Duration::from_secs(60);

/// How soon after the idle stop of a worker a new start of its key doubles
/// the grace.
pub const WINDOW: Duration = Duration::from_secs(60);

/// The graces of the keys of the workers.
#[derive(Debug)]
pub struct Graces<K> {
    /// The grace of every worker, which does not adapt: a debug build whose
    /// test sets one.
    fixed: Option<Duration>,
    /// When the last worker of each key stopped when idle, within
    /// [`WINDOW`], and its grace.
    stops: Mutex<HashMap<K, (Instant, Duration)>>,
}

impl<K: Hash + Eq + Clone> Graces<K> {
    /// The graces that adapt, or `fixed` for every worker if it is given.
    pub fn new(fixed: Option<Duration>) -> Self {
        Self {
            fixed,
            stops: Mutex::default(),
        }
    }

    /// The grace of a new worker of `key`, which starts at `now`.
    pub fn of_start(&self, key: &K, now: Instant) -> Duration {
        if let Some(fixed) = self.fixed {
            return fixed;
        }
        let stopped = self
            .stops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
        match stopped {
            Some((at, grace)) if now.saturating_duration_since(at) < WINDOW => {
                grace.saturating_mul(2).clamp(BASE, MOST)
            }
            _ => BASE,
        }
    }

    /// Records that the worker of `key`, whose grace was `grace`, stopped
    /// when idle at `now`. It forgets each stop older than [`WINDOW`], so
    /// it holds at most one stop for each key that stopped in the window.
    pub fn stopped(&self, key: &K, now: Instant, grace: Duration) {
        if self.fixed.is_some() {
            return;
        }
        let mut stops = self.stops.lock().unwrap_or_else(PoisonError::into_inner);
        stops.retain(|_, (at, _)| now.saturating_duration_since(*at) < WINDOW);
        stops.insert(key.clone(), (now, grace));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_gives_the_base_grace_to_a_first_start() {
        let graces = Graces::new(None);

        assert_eq!(graces.of_start(&"club", Instant::now()), BASE);
    }

    #[test]
    fn it_doubles_the_grace_of_a_key_that_wakes_soon_after_it_stopped_up_to_the_most() {
        let graces = Graces::new(None);
        let mut now = Instant::now();
        let mut grace = graces.of_start(&"club", now);
        let mut seen = vec![grace];

        for _ in 0..6 {
            now += grace;
            graces.stopped(&"club", now, grace);
            now += Duration::from_secs(10);
            grace = graces.of_start(&"club", now);
            seen.push(grace);
        }

        let seconds: Vec<u64> = seen.iter().map(Duration::as_secs).collect();
        assert_eq!(seconds, [5, 10, 20, 40, 60, 60, 60]);
    }

    #[test]
    fn it_gives_the_base_grace_again_after_a_long_pause() {
        let graces = Graces::new(None);
        let now = Instant::now();
        graces.stopped(&"club", now, MOST);

        assert_eq!(graces.of_start(&"club", now + WINDOW), BASE);
    }

    #[test]
    fn it_adapts_each_key_on_its_own_and_forgets_old_stops() {
        let graces = Graces::new(None);
        let now = Instant::now();
        graces.stopped(&"club", now, BASE);
        graces.stopped(&"garden", now + WINDOW, BASE);

        assert_eq!(graces.of_start(&"garden", now + WINDOW), BASE * 2);
        assert_eq!(graces.of_start(&"club", now + WINDOW), BASE);
        assert!(graces.stops.lock().unwrap().is_empty());
    }

    #[test]
    fn it_keeps_a_fixed_grace() {
        let fixed = Duration::from_millis(200);
        let graces = Graces::new(Some(fixed));
        let now = Instant::now();
        graces.stopped(&"club", now, fixed);

        assert_eq!(graces.of_start(&"club", now), fixed);
    }
}
