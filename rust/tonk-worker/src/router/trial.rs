//! What a build that is being tried may reach.
//!
//! Opening a space moves it to the release that opened it, and the move is
//! pushed. A preview is given to people who hold real links and real
//! accounts, so a build served from anywhere but tonk's own hosts talks to
//! the service it is served from, or to one on this machine, and to no
//! other. It can then be tried without a real space or account being
//! touched, whatever link is pasted into it.

use url::{Host, Url};

/// The hosts tonk is served from to the people who use it.
const RELEASED: [&str; 3] = ["tonk.network", "staging.tonk.xyz", "tonk.foundation"];

/// Whether `address` is on this machine.
fn is_local(address: &Url) -> bool {
    match address.host() {
        Some(Host::Domain(name)) => name == "localhost" || name.ends_with(".localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Whether a worker served from `own` may talk to `address`.
fn admits(own: &Url, address: &Url) -> bool {
    own.host_str().is_some_and(|host| RELEASED.contains(&host))
        || own.origin() == address.origin()
        || is_local(address)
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
    if admits(&own, &address) {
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

    fn at(own: &str, address: &str) -> bool {
        admits(&Url::parse(own).unwrap(), &Url::parse(address).unwrap())
    }

    #[dialog_common::test]
    fn it_keeps_a_trial_to_its_own_service() {
        for own in [
            "https://tonk-access-service-pr-7.example.workers.dev/",
            "http://localhost:8080/",
            "https://tonk.network.example/",
        ] {
            for real in [
                "https://tonk.network/ucan/",
                "https://tonk.foundation/ucan/",
                "https://staging.tonk.xyz/ucan/",
                "https://accounts.tonk.xyz/",
                "https://tonk-access-service-pr-8.example.workers.dev/ucan/",
            ] {
                assert!(!at(own, real), "{own} reaches {real}");
            }
            assert!(at(own, &format!("{own}ucan/")), "{own} reaches itself");
            assert!(at(own, "http://127.0.0.1:9000/ucan/"));
        }
    }

    #[dialog_common::test]
    fn it_leaves_a_released_tonk_as_it_was() {
        assert!(at("https://tonk.foundation/", "https://tonk.network/ucan/"));
        assert!(at(
            "https://tonk.network/",
            "https://self.hosted.example/ucan/"
        ));
    }
}
