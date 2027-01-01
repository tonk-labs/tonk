//! What a build that is being tried may reach.
//!
//! Opening a space moves it to the release that opened it, and the move is
//! pushed. A preview is given to people who hold real links and real
//! accounts, so a trial talks to the service it is served from, or to one on
//! this machine, and to no other. It can then be tried without a real space
//! or account being touched, whatever link is pasted into it.
//!
//! The build says whether it is one ([`dialog_reactor::trial::BUILD`]), and
//! not the host it is served from: a trial put on a host of tonk's own is
//! still a trial, and a release anyone serves is still a release.

use dialog_reactor::trial::{Build, build};
use url::{Host, Url};

/// Whether `address` is on this machine.
fn is_local(address: &Url) -> bool {
    match address.host() {
        Some(Host::Domain(name)) => name == "localhost" || name.ends_with(".localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Whether a worker of `build` served from `own` may talk to `address`.
fn admits(build: Build, own: &Url, address: &Url) -> bool {
    build == Build::Release || own.origin() == address.origin() || is_local(address)
}

/// Refuse `address` when this worker is a build being tried and the
/// address is somebody else's service.
///
/// A native host has no origin of its own and is not refused.
///
/// # Errors
///
/// Says which host was refused, in words for the person who asked.
pub(super) fn admit(address: &str) -> Result<(), String> {
    let Some(own) = super::repository::worker_origin().and_then(|own| Url::parse(&own).ok()) else {
        return Ok(());
    };
    let address = Url::parse(address.trim()).map_err(|_| format!("{address} is not an address"))?;
    if admits(build(), &own, &address) {
        return Ok(());
    }
    Err(format!(
        "This is a trial of Tonk. It does not open spaces or accounts kept at {}, so that \
         nothing real is changed by it.",
        address.host_str().unwrap_or("another host")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_service_worker);

    fn at(build: Build, own: &str, address: &str) -> bool {
        let [own, address] = [own, address].map(|url| Url::parse(url).unwrap());
        admits(build, &own, &address)
    }

    const HOSTS: [&str; 6] = [
        "https://tonk.network/",
        "https://staging.tonk.xyz/",
        "https://tonk.foundation/",
        "https://tonk-access-service-pr-7.example.workers.dev/",
        "https://tonk.network.example/",
        "http://localhost:8080/",
    ];

    const OTHERS: [&str; 5] = [
        "https://tonk.network/ucan/",
        "https://tonk.foundation/ucan/",
        "https://staging.tonk.xyz/ucan/",
        "https://accounts.tonk.xyz/",
        "https://tonk-access-service-pr-8.example.workers.dev/ucan/",
    ];

    #[dialog_common::test]
    fn it_keeps_a_trial_to_its_own_service_on_any_host() {
        for own in HOSTS {
            for other in OTHERS.iter().filter(|other| !other.starts_with(own)) {
                assert!(!at(Build::Trial, own, other), "{own} reaches {other}");
            }
            assert!(at(Build::Trial, own, &format!("{own}ucan/")));
            assert!(at(Build::Trial, own, "http://127.0.0.1:9000/ucan/"));
        }
    }

    #[dialog_common::test]
    fn it_lets_a_release_reach_every_service_from_any_host() {
        for own in HOSTS {
            for other in OTHERS {
                assert!(at(Build::Release, own, other), "{own} is kept from {other}");
            }
            assert!(at(Build::Release, own, "https://self.hosted.example/ucan/"));
        }
    }
}
