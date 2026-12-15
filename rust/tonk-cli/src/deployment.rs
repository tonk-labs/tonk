//! Provider-matched deployment-default discovery for native profiles.

use anyhow::{Context, Result, bail};
use tonk_worker_api::DeploymentConfig;
use url::Url;

/// Content-service endpoints advertised by the deployment that hosted the
/// account ceremony.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeploymentDefaults {
    /// Normalized origin that hosted the ceremony.
    pub ceremony_origin: Url,
    /// Same-origin UCAN content endpoint.
    ///
    /// Revocations are addressed here too. A revocation is an ordinary
    /// `ucan/revoke` invocation, so it goes where every other invocation
    /// goes; the deployment stopped advertising a relay of its own when the
    /// standalone revocation registry was deleted, and nothing here records
    /// one.
    pub access_remote: Url,
    /// Access-service signing identity advertised by the same deployment.
    /// Older deployments may omit it; callers that require service-bound
    /// authorization must reject that absence themselves.
    pub service_did: Option<String>,
}

/// Discover content defaults from the exact deployment used for account
/// linking.
///
/// The config is fetched to confirm the deployment answers at all —
/// a 404 there is what "deployment configuration is invalid" means —
/// and the access remote comes from the origin that served it.
pub async fn discover(account_url: &str) -> Result<DeploymentDefaults> {
    let ceremony_origin = ceremony_origin(account_url)?;
    let endpoint = ceremony_origin
        .join("/.well-known/tonk")
        .context("failed to form deployment discovery URL")?;
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(3))
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .context("failed to build deployment discovery client")?;
    let config = client
        .get(endpoint)
        .send()
        .await
        .context("deployment discovery is unavailable")?
        .error_for_status()
        .context("deployment discovery returned an error")?
        .json::<DeploymentConfig>()
        .await
        .context("deployment discovery returned malformed configuration")?;
    let service_did = config.service_did.filter(|did| !did.trim().is_empty());
    let access_remote = ceremony_origin
        .join("/ucan/")
        .context("failed to form deployment access URL")?;
    Ok(DeploymentDefaults {
        ceremony_origin,
        access_remote,
        service_did,
    })
}

/// Optional deployment restriction for accountless invitation imports.
/// When set (or `--via` is given), an invitation must name this
/// deployment; when unset, the invitation's own deployment is used, as the
/// browser does.
pub const CONNECTION_ORIGIN_ENV: &str = "TONK_CONNECTION_ORIGIN";

fn connection_origin(explicit: Option<&str>) -> Result<Url> {
    match explicit {
        None => ceremony_origin(crate::account::DEFAULT_LINK_PAGE),
        Some(value) => {
            let url = validated_http_url(value, "connection deployment origin")?;
            anyhow::ensure!(
                url.path() == "/" && url.query().is_none() && url.fragment().is_none(),
                "connection deployment must be an origin without a path, query or fragment"
            );
            origin_url(&url)
        }
    }
}

/// Resolve the deployment a signed invitation names. By default that is the
/// invitation's own deployment, the same one a browser join uses; `--via` or
/// [`CONNECTION_ORIGIN_ENV`] restricts it to a configured deployment. Either
/// way the endpoint must be a deployment's `/ucan/` route, and the deployment
/// must answer its discovery document. No account is loaded and no approval
/// page is opened.
pub async fn discover_connection_remote(claimed_remote: &Url, via: Option<&str>) -> Result<Url> {
    let configured = match via {
        Some(via) => Some(via.to_owned()),
        None => crate::invocation::var(CONNECTION_ORIGIN_ENV)
            .map(Some)
            .or_else(|error| match error {
                std::env::VarError::NotPresent => Ok(None),
                std::env::VarError::NotUnicode(_) => {
                    Err(anyhow::anyhow!("connection deployment origin is not UTF-8"))
                }
            })?,
    };
    discover_connection_remote_at(claimed_remote, configured.as_deref()).await
}

async fn discover_connection_remote_at(
    claimed_remote: &Url,
    explicit: Option<&str>,
) -> Result<Url> {
    let origin = match explicit {
        Some(_) => connection_origin(explicit)?,
        None => claimed_origin(claimed_remote)?,
    };
    let remote = origin.join("/ucan/")?;
    anyhow::ensure!(
        *claimed_remote == remote,
        "connection_untrusted_route: this invitation is for {}, but joining is restricted to {origin} \
         (by --via or {CONNECTION_ORIGIN_ENV})",
        claimed_origin(claimed_remote)
            .map(|claimed| claimed.to_string())
            .unwrap_or_else(|_| claimed_remote.to_string()),
    );
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(3))
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .context("failed to build connection discovery client")?;
    let response = client
        .get(origin.join("/.well-known/tonk")?)
        .send()
        .await
        .context("connection deployment discovery is unavailable")?;
    anyhow::ensure!(
        response.status().is_success(),
        "connection deployment discovery failed"
    );
    let _: DeploymentConfig = response
        .json()
        .await
        .context("connection deployment configuration is invalid")?;
    Ok(remote)
}

/// The deployment origin of an invitation's signed endpoint, held to the same
/// rules as a configured origin: https (or loopback http), no userinfo.
fn claimed_origin(claimed_remote: &Url) -> Result<Url> {
    let url = validated_http_url(claimed_remote.as_str(), "invitation endpoint")?;
    origin_url(&url)
}

/// The registry record for a freshly linked account.
///
/// Discovery enriches this record; it does not gate it. The link is already
/// complete by the time discovery runs — the grant is installed, the
/// provider attachment persisted, the session active — so a deployment that
/// cannot be reached leaves the endpoints unset rather than costing the
/// account its only registry row. Every reader of those endpoints already
/// answers "sign in again" when they are missing, which is a state the
/// device can act on; a missing record is one where `status` and the
/// registry disagree about whether this device is signed in at all.
pub fn account_record(
    root_did: &str,
    ceremony_page: &str,
    defaults: Option<&DeploymentDefaults>,
) -> crate::space::AccountRecord {
    let mut record = crate::space::AccountRecord::new(root_did);
    match defaults {
        Some(defaults) => {
            record.ceremony_origin = Some(defaults.ceremony_origin.to_string());
            record.access_remote = Some(defaults.access_remote.to_string());
        }
        // The origin is the one part discovery never needed the network
        // for, and it is what a later sign-in reads to know where to ask.
        None => {
            record.ceremony_origin = ceremony_origin(ceremony_page)
                .ok()
                .map(|origin| origin.to_string());
        }
    }
    record
}

/// Validate a ceremony URL and return only its origin for safe persistence.
pub fn ceremony_origin(account_url: &str) -> Result<Url> {
    let ceremony = validated_http_url(account_url, "account ceremony URL")?;
    origin_url(&ceremony)
}

fn validated_http_url(value: &str, label: &str) -> Result<Url> {
    let url = Url::parse(value).with_context(|| format!("invalid {label}"))?;
    if url.scheme() != "https" && url.scheme() != "http" {
        bail!("{label} must use https (or loopback http)");
    }
    if url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() {
        bail!("{label} must be an absolute URL without userinfo");
    }
    if url.scheme() == "http" && !url.host().is_some_and(is_loopback) {
        bail!("{label} must use https unless its host is loopback");
    }
    Ok(url)
}

fn is_loopback(host: url::Host<&str>) -> bool {
    match host {
        url::Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
    }
}

fn origin_url(url: &Url) -> Result<Url> {
    Url::parse(&format!("{}/", url.origin().ascii_serialization()))
        .context("account ceremony URL has no usable origin")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::get};

    async fn deployment_server(
        account_path: &str,
    ) -> Result<(String, tokio::task::JoinHandle<()>)> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let account: Url = format!("{origin}{account_path}").parse()?;
        let app = Router::new().route(
            "/.well-known/tonk",
            get(move || {
                let account = account.clone();
                async move {
                    let _ = &account;
                    Json(DeploymentConfig::default())
                }
            }),
        );
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok((origin, handle))
    }

    #[tokio::test]
    async fn connection_discovery_restricts_to_a_configured_origin() -> Result<()> {
        let (origin, server) = deployment_server("/accounts/").await?;
        let remote: Url = format!("{origin}/ucan/").parse()?;
        assert_eq!(
            discover_connection_remote_at(&remote, Some(&origin)).await?,
            remote
        );
        let mismatch: Url = "https://untrusted.example/ucan/".parse()?;
        let error = discover_connection_remote_at(&mismatch, Some(&origin))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("connection_untrusted_route"), "{error}");
        // Names both sides and how the restriction was set.
        assert!(error.contains("https://untrusted.example/"), "{error}");
        assert!(error.contains(&origin), "{error}");
        assert!(error.contains(CONNECTION_ORIGIN_ENV), "{error}");
        server.abort();
        Ok(())
    }

    /// With nothing configured, an invitation joins through its own
    /// deployment, as a browser join does.
    #[tokio::test]
    async fn connection_discovery_defaults_to_the_invitation_deployment() -> Result<()> {
        let (origin, server) = deployment_server("/accounts/").await?;
        let remote: Url = format!("{origin}/ucan/").parse()?;
        assert_eq!(discover_connection_remote_at(&remote, None).await?, remote);
        server.abort();
        Ok(())
    }

    /// Following the invitation's deployment still requires it to be one: the
    /// endpoint is its origin's `/ucan/` route, over https or loopback http,
    /// and the origin serves a discovery document.
    #[tokio::test]
    async fn connection_discovery_requires_the_invitation_to_name_a_deployment() -> Result<()> {
        let (origin, server) = deployment_server("/accounts/").await?;
        let elsewhere: Url = format!("{origin}/other/").parse()?;
        assert!(
            discover_connection_remote_at(&elsewhere, None)
                .await
                .unwrap_err()
                .to_string()
                .starts_with("connection_untrusted_route")
        );
        server.abort();

        let plaintext: Url = "http://deployment.example/ucan/".parse()?;
        assert!(
            discover_connection_remote_at(&plaintext, None)
                .await
                .is_err()
        );

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let silent = format!("http://{}/ucan/", listener.local_addr()?);
        let empty = tokio::spawn(async move {
            let _ = axum::serve(listener, Router::new()).await;
        });
        let error = discover_connection_remote_at(&silent.parse()?, None)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(error, "connection deployment discovery failed");
        empty.abort();
        Ok(())
    }

    #[tokio::test]
    async fn connection_discovery_refuses_redirects() -> Result<()> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let app = Router::new().route(
            "/.well-known/tonk",
            get(|| async {
                axum::response::Redirect::temporary("https://untrusted.example/.well-known/tonk")
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let remote: Url = format!("{origin}/ucan/").parse()?;
        assert_eq!(
            discover_connection_remote_at(&remote, Some(&origin))
                .await
                .unwrap_err()
                .to_string(),
            "connection deployment discovery failed"
        );
        server.abort();
        Ok(())
    }

    #[test]
    fn connection_origin_is_independent_of_account_and_invite_data() {
        assert_eq!(
            connection_origin(None).unwrap().as_str(),
            "https://tonk.network/"
        );
        for invalid in [
            "http://remote.example",
            "https://example.test/path",
            "https://example.test/#secret",
            "https://user:secret@example.test",
        ] {
            assert!(connection_origin(Some(invalid)).is_err());
        }
    }

    #[tokio::test]
    async fn it_discovers_the_access_remote_from_the_ceremony_deployment() -> Result<()> {
        let (origin, server) = deployment_server("/accounts/").await?;
        let defaults = discover(&format!("{origin}/settings/link?intent=login")).await?;
        assert_eq!(defaults.ceremony_origin.as_str(), format!("{origin}/"));
        assert_eq!(defaults.access_remote.as_str(), format!("{origin}/ucan/"));
        server.abort();
        Ok(())
    }

    #[test]
    fn it_rejects_unsafe_ceremony_urls_before_network_access() {
        for url in [
            "relative",
            "ftp://deployment.example/settings/link",
            "https://user@deployment.example/settings/link",
            "http://deployment.example/settings/link",
        ] {
            let error = validated_http_url(url, "account ceremony URL")
                .expect_err("unsafe URL must be rejected");
            assert!(!error.to_string().is_empty());
        }
    }

    #[dialog_common::test]
    async fn it_records_every_endpoint_the_deployment_advertised() -> Result<()> {
        let (origin, server) = deployment_server("/accounts/").await?;
        let page = format!("{origin}/settings/link?intent=login");
        let defaults = discover(&page).await?;
        let record = account_record("did:key:zRoot", &page, Some(&defaults));
        assert_eq!(record.root, "did:key:zRoot");
        assert_eq!(
            record.ceremony_origin.as_deref(),
            Some(&*format!("{origin}/"))
        );
        assert_eq!(
            record.access_remote.as_deref(),
            Some(&*format!("{origin}/ucan/"))
        );
        server.abort();
        Ok(())
    }

    #[dialog_common::test]
    async fn it_records_the_ceremony_origin_when_discovery_fails() -> Result<()> {
        let record = account_record(
            "did:key:zRoot",
            "https://deployment.example/settings/link?intent=login",
            None,
        );
        assert_eq!(record.root, "did:key:zRoot");
        assert_eq!(
            record.ceremony_origin.as_deref(),
            Some("https://deployment.example/")
        );
        assert_eq!(record.access_remote, None);
        Ok(())
    }

    #[dialog_common::test]
    async fn it_records_the_root_alone_when_the_ceremony_url_is_unusable() -> Result<()> {
        let record = account_record("did:key:zRoot", "not-a-url", None);
        assert_eq!(record.root, "did:key:zRoot");
        assert_eq!(record.ceremony_origin, None);
        assert_eq!(record.access_remote, None);
        Ok(())
    }
}
