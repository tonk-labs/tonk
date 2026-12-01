//! What keeps the daemon busy, and the idle rule. See PDD001, "When the Daemon
//! Is Idle".
//!
//! The daemon is idle when no lease is open and no request is in flight:
//!
//! ```text
//! on lease opened or request accepted:
//!     cancel the idle timer
//! on lease closed or request finished:
//!     if leases == 0 and in_flight == 0:
//!         start the idle timer
//! on daemon ready:
//!     if leases == 0 and in_flight == 0:
//!         start the idle timer
//! on idle timer fired:
//!     shut down
//! ```
//!
//! [`Activity::idle_for`] is that rule as a future: it completes when the idle
//! timer fires.

use std::time::Duration;

use tokio::sync::watch;

/// The leases and the requests in flight at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Load {
    /// The open leases. A lease is not a request in flight. See `lease`.
    pub leases: usize,
    pub in_flight: usize,
}

impl Load {
    fn is_idle(self) -> bool {
        self.leases == 0 && self.in_flight == 0
    }
}

/// The leases and the requests in flight of the daemon. Clones share them.
#[derive(Clone, Debug)]
pub struct Activity(watch::Sender<Load>);

impl Default for Activity {
    fn default() -> Self {
        Self(watch::Sender::new(Load::default()))
    }
}

impl Activity {
    /// The leases and the requests in flight now.
    pub fn load(&self) -> Load {
        *self.0.borrow()
    }

    /// Counts one more request in flight until the returned guard drops.
    pub fn enter_request(&self) -> Request {
        self.0.send_modify(|load| load.in_flight += 1);
        Request(self.clone())
    }

    /// Counts one more open lease until the returned guard drops.
    pub fn enter_lease(&self) -> Lease {
        self.0.send_modify(|load| load.leases += 1);
        Lease(self.clone())
    }

    /// Completes once the daemon has been idle for `timer` without a break.
    ///
    /// Each change of the load cancels a running idle timer. The timer starts
    /// again, in full, when the load is idle once more. A `timer` too long to
    /// add to the current time is a timer that never fires, because
    /// `tokio::time::sleep` saturates the deadline instead of overflowing.
    pub async fn idle_for(&self, timer: Duration) {
        let mut load = self.0.subscribe();
        loop {
            // `self` holds the sender, so the channel cannot close.
            if load.wait_for(|load| load.is_idle()).await.is_err() {
                return std::future::pending().await;
            }
            tracing::debug!(?timer, "idle; the idle timer started");
            tokio::select! {
                // A request that arrives as the timer fires cancels it.
                biased;
                _ = load.changed() => tracing::debug!("busy; the idle timer stopped"),
                () = tokio::time::sleep(timer) => return,
            }
        }
    }
}

/// One request in flight. Dropping it ends the request.
#[derive(Debug)]
pub struct Request(Activity);

impl Drop for Request {
    fn drop(&mut self) {
        (self.0).0.send_modify(|load| load.in_flight -= 1);
    }
}

/// One open lease. Dropping it closes the lease.
#[derive(Debug)]
pub struct Lease(Activity);

impl Drop for Lease {
    fn drop(&mut self) {
        (self.0).0.send_modify(|load| load.leases -= 1);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use tokio::time::timeout;

    use super::*;

    const TIMER: Duration = Duration::from_millis(100);

    #[test]
    fn it_counts_a_request_until_its_guard_drops() {
        let activity = Activity::default();

        let request = activity.enter_request();
        assert_eq!(
            activity.load(),
            Load {
                leases: 0,
                in_flight: 1
            }
        );

        drop(request);
        assert_eq!(activity.load(), Load::default());
    }

    #[test]
    fn it_counts_a_lease_apart_from_the_requests_until_its_guard_drops() {
        let activity = Activity::default();

        let lease = activity.enter_lease();
        assert_eq!(
            activity.load(),
            Load {
                leases: 1,
                in_flight: 0
            }
        );

        drop(lease);
        assert_eq!(activity.load(), Load::default());
    }

    #[tokio::test]
    async fn it_does_not_fire_while_a_lease_is_open() {
        let activity = Activity::default();
        let lease = activity.enter_lease();

        let fired = timeout(TIMER * 3, activity.idle_for(TIMER)).await;

        assert!(fired.is_err(), "the idle timer fired with a lease open");
        drop(lease);
    }

    #[tokio::test]
    async fn it_fires_one_idle_timer_after_the_daemon_is_ready() {
        let activity = Activity::default();
        let started = Instant::now();

        activity.idle_for(TIMER).await;

        assert!(started.elapsed() >= TIMER);
    }

    #[tokio::test]
    async fn it_does_not_fire_while_a_request_is_in_flight() {
        let activity = Activity::default();
        let request = activity.enter_request();

        let fired = timeout(TIMER * 3, activity.idle_for(TIMER)).await;

        assert!(
            fired.is_err(),
            "the idle timer fired with a request in flight"
        );
        drop(request);
    }

    #[tokio::test]
    async fn it_starts_the_timer_again_when_the_last_request_finishes() {
        let activity = Activity::default();
        let request = activity.enter_request();
        let finished = Instant::now() + TIMER * 2;
        let finisher = tokio::spawn(async move {
            tokio::time::sleep_until(finished.into()).await;
            drop(request);
        });

        activity.idle_for(TIMER).await;

        assert!(
            Instant::now() >= finished + TIMER,
            "the idle timer should run in full after the request"
        );
        finisher.await.unwrap();
    }

    #[tokio::test]
    async fn it_cancels_a_running_timer_when_a_request_arrives() {
        let activity = Activity::default();
        let busy = activity.clone();
        // A request arrives halfway through the first idle timer, and lasts
        // briefly. The timer then runs in full from its end.
        let finished = Instant::now() + TIMER / 2 + TIMER / 4;
        let requester = tokio::spawn(async move {
            tokio::time::sleep(TIMER / 2).await;
            let request = busy.enter_request();
            tokio::time::sleep_until(finished.into()).await;
            drop(request);
        });

        activity.idle_for(TIMER).await;

        assert!(Instant::now() >= finished + TIMER);
        requester.await.unwrap();
    }

    /// The duration parser accepts up to `u64::MAX` seconds, which overflows
    /// `Instant::now() + timer`.
    #[tokio::test]
    async fn it_never_fires_a_timer_too_long_to_add_to_now() {
        let activity = Activity::default();

        let fired = timeout(TIMER, activity.idle_for(Duration::MAX)).await;

        assert!(fired.is_err(), "an endless idle timer fired");
    }
}
