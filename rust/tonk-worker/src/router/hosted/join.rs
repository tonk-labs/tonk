//! A passlink presented to the join tool grants the connected agent the
//! read or write access carried by that link. The writer verifies the link
//! and retains only chains attenuated to the agent. Older clients may
//! explicitly request less access through the app-only accept tool.

use axum::body::Body;
use axum::http::{Method, Request, header};
use dialog_ucan_core::time::Timestamp;
use dialog_ucan_core::{Container, DelegationChain, Tag};
use dialog_varsig::{Did, Principal as _};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tonk_invite::connection::{AgentAccess as Level, DEFAULT_GRANT_TTL_SECONDS};
use tonk_invite::{Invite, InviteAudience};

use super::access::{DirectoryEntry, reaches};
use super::mcp::{Verified, Writers};

/// The model-visible tool that reads an invite link and shows the card.
pub const JOIN: &str = "tonk_join_space";

/// The app-only tool the card joins with.
pub const ACCEPT: &str = "tonk_join_accept";

/// The join card's resource.
pub const CARD_URI: &str = "ui://tonk/join-v1.html";

/// The agent space writer's route that reads a link, and joins with it
/// when asked (`POST`, a [`LinkRequest`] as JSON, answered with a
/// [`LinkAnswer`]).
pub const LINK_ROUTE: &str = "/api/access/link";

/// The MIME type MCP Apps hosts render.
const CARD_MIME: &str = "text/html;profile=mcp-app";

/// The join card.
const CARD: &str = include_str!("join/card.html");

/// The longest link accepted, in bytes.
const MAX_LINK: usize = 4096;

/// What a link offers the agent: the space, and whether it may write.
#[derive(Debug)]
pub struct Offer {
    invite: Invite,
    /// The space the link opens.
    pub subject: Did,
    /// The space's name, as the invitation records it.
    pub name: Option<String>,
    /// Whether the link allows writing as well as reading.
    pub write: bool,
    /// Where the space syncs.
    pub remote: url::Url,
}

impl Offer {
    /// Read a parsed `invite` as what it offers an agent.
    ///
    /// # Errors
    ///
    /// When the invite is addressed to someone else (only an open invite
    /// can be redelegated to the agent), names no place to sync, has run
    /// out, or grants not even reading.
    pub fn of(invite: Invite) -> Result<Self, String> {
        if !matches!(invite.audience, InviteAudience::Open { .. }) {
            return Err(
                "This invitation is addressed to one person, so an agent cannot join with it. \
                 Ask for a passlink instead."
                    .into(),
            );
        }
        let chain = &invite.chain;
        let now = Timestamp::now().to_unix();
        if chain.expiration().is_some_and(|at| at.to_unix() <= now) {
            return Err("This invitation has expired. Ask for a new link.".into());
        }
        let allows = |verb| {
            chain
                .proofs()
                .all(|delegation| reaches(&delegation.command().0, verb))
        };
        if !allows("get") {
            return Err("This invitation does not let anyone read the space.".into());
        }
        let remote = match tonk_invite::home_address(chain) {
            Ok(Some(remote)) => remote,
            _ => invite
                .remote_url
                .clone()
                .ok_or_else(|| "This invitation names no place the space syncs.".to_owned())?,
        };
        Ok(Self {
            subject: invite.subject().clone(),
            name: invite.space_name.clone(),
            write: allows("put"),
            remote,
            invite,
        })
    }

    /// The chains that let `agent` reach the space with `access`: the
    /// link's key delegates each scope of `access` to `agent`, expiring
    /// when the link does or after 90 days, whichever is first.
    ///
    /// # Errors
    ///
    /// When `access` asks to write and the link allows only reading, or a
    /// delegation does not build.
    pub async fn grant(
        &self,
        agent: &Did,
        access: Level,
        now: Timestamp,
    ) -> Result<Vec<DelegationChain>, String> {
        if access == Level::ReadWrite && !self.write {
            return Err("This invitation lets an agent read the space, not change it.".into());
        }
        let signer = self
            .invite
            .signer()
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "This invitation cannot be passed on to an agent.".to_owned())?;
        let scopes = tonk_invite::connection::agent_grant_scopes(&self.subject, access);
        let lifetime = now.to_unix() + DEFAULT_GRANT_TTL_SECONDS;
        let until = self
            .invite
            .chain
            .expiration()
            .map_or(lifetime, |at| at.to_unix().min(lifetime));
        let expires = Timestamp::try_from(i128::from(until)).map_err(|error| error.to_string())?;
        let ancestors = vec![self.invite.chain.clone(); scopes.len()];
        let bundle = super::super::agent_connections::issue_to_recipient(
            agent,
            signer.into(),
            ancestors,
            &scopes,
            &self.remote,
            now,
            expires,
        )
        .await
        .map_err(|error| format!("The invitation could not be passed on: {error}"))?;
        Ok(bundle.chains().to_vec())
    }
}

/// The authority retained for one anonymous join. Each redemption generates
/// a fresh principal, even when two guests present the same passlink.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct GuestGrant {
    seed: [u8; 32],
    write: bool,
    chains: Vec<DelegationChain>,
    space: Did,
    remote: url::Url,
}

impl Drop for GuestGrant {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.seed);
    }
}

impl GuestGrant {
    /// Redeem a link on this service. Check its origin before any ticket fetch.
    pub async fn from_link(link: &str, remote: &url::Url) -> Result<(Self, Value), String> {
        let parsed = url::Url::parse(link.trim()).map_err(|_| "Paste the full passlink.")?;
        let allowed = |url: &url::Url| {
            url.origin() == remote.origin() && url.username().is_empty() && url.password().is_none()
        };
        if link.len() > MAX_LINK || !allowed(&parsed) {
            return Err("Use a passlink from this access service.".into());
        }
        let expanded = if parsed.path().starts_with("/@/") {
            let expanded = expand(link).await?;
            let url = url::Url::parse(&expanded).map_err(|_| "Invalid shortened link.")?;
            if !allowed(&url) {
                return Err("The shortened link leads to another access service.".into());
            }
            expanded
        } else {
            parsed.to_string()
        };
        let invite = super::super::join::parse_invite(&expanded)
            .await
            .map_err(|failure| failure.kind().message().to_owned())?;
        let offer = Offer::of(invite)?;
        let grant = Self::redeem(&offer, remote).await?;
        // Check the complete chain against the live service before claiming a join.
        grant.execute(None).await?;
        let receipt = json!({"guest":true,"space":offer.subject,"name":offer.name,"access":if offer.write {"write"} else {"read"}});
        Ok((grant, receipt))
    }

    /// Execute on the invited space's main branch, after a fresh pull. The
    /// caller serializes operations for this guest. Each operation has a fresh
    /// peer so a refused write cannot be published by a subsequent request.
    pub async fn run(&self, write: bool, document: &str) -> Result<Value, String> {
        if document.trim().is_empty() {
            return Err("Supply a Tonk document.".into());
        }
        if write && !self.write {
            return Err("This passlink only grants read access.".into());
        }
        self.execute(Some((write, document))).await
    }

    async fn execute(&self, operation: Option<(bool, &str)>) -> Result<Value, String> {
        let path = format!("tonk-guest-{}", rand::random::<u128>());
        #[cfg(not(target_arch = "wasm32"))]
        let path = std::env::temp_dir()
            .join(path)
            .to_string_lossy()
            .into_owned();
        let peer = self
            .open(dialog_effects::storage::Directory::At(path))
            .await
            .map_err(|_| "Could not mount the invited space.")?;
        let call = |route: &str, document: &str| {
            Request::post(format!(
                "/api/repository/{}/branch/main/{route}",
                self.space
            ))
            .header(header::CONTENT_TYPE, "text/plain")
            .body(Body::from(document.to_owned()))
            .expect("static guest route")
        };
        let answer = async {
            if !peer.call(call("sync/pull", "")).await.status().is_success() {
                return Err("The space refused the pull.".into());
            }
            let Some((write, document)) = operation else {
                return Ok(Value::Null);
            };
            let route = if write {
                "evaluate?transact=true&refuse_key_commands=true"
            } else {
                "evaluate?transact=false"
            };
            let response = peer.call(call(route, document)).await;
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .map_err(|_| "The answer is too large. Narrow the document.")?;
            if !status.is_success() {
                return Err(format!("The space refused the document ({status})."));
            }
            if write && !peer.call(call("sync/push", "")).await.status().is_success() {
                return Err("The push was not confirmed. Query before retrying.".into());
            }
            Ok(serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned())))
        }
        .await;
        peer.close().await;
        answer
    }

    /// Attenuate the passlink to a fresh guest. The caller supplies the
    /// configured service endpoint so an invitation cannot select an upstream.
    pub async fn redeem(offer: &Offer, remote: &url::Url) -> Result<Self, String> {
        if &offer.remote != remote {
            return Err("This passlink belongs to another access service.".into());
        }
        let seed = zeroize::Zeroizing::new(rand::random());
        let signer = dialog_credentials::Ed25519Signer::import(&*seed)
            .await
            .map_err(|error| error.to_string())?;
        let access = if offer.write {
            Level::ReadWrite
        } else {
            Level::Read
        };
        let chains = offer.grant(&signer.did(), access, Timestamp::now()).await?;
        Ok(Self {
            seed: *seed,
            write: offer.write,
            chains,
            space: offer.subject.clone(),
            remote: remote.clone(),
        })
    }

    /// Mount only the invited space using the guest's own chains. This
    /// does not require an account, an agent space, or the passlink seed.
    pub async fn open(
        &self,
        directory: dialog_effects::storage::Directory,
    ) -> Result<super::HostedPeer, crate::TonkWorkerError> {
        let peer = super::HostedPeer::open_for_agent_in(
            directory,
            &self.seed,
            &self.chains,
            dialog_repository::HeldCaches::with_budget(super::NODE_CACHE_BUDGET),
        )
        .await?;
        if let Err(error) = peer.mount(&self.space, &self.remote).await {
            peer.close().await;
            return Err(error);
        }
        Ok(peer)
    }
}

/// Read `link`: expand a `/@/` shortcut, fetch the ticket a ticket link's
/// space keeps for it, or parse an `access=` link, and answer what it
/// offers. Changes nothing: fetching a ticket is a `/use/get/ticket/claim`
/// read, which the access service answers from storage without recording
/// or consuming anything, so the link works as often as it is read.
///
/// A shortcut is expanded only when it is on one of Tonk's own origins
/// ([`SHORTCUT_HOSTS`], or `origin`, the one this endpoint is served at),
/// so a pasted link never makes this service request some other host.
///
/// # Errors
///
/// A sentence for the person, never one that repeats the link.
pub async fn read_link(link: &str, origin: Option<&str>) -> Result<Offer, String> {
    let link = link.trim();
    if link.is_empty() || link.len() > MAX_LINK {
        return Err("Paste the whole Tonk invite link.".into());
    }
    let parsed = url::Url::parse(link).map_err(|_| "That is not a Tonk invite link.".to_owned())?;
    let secure = match parsed.scheme() {
        "https" => parsed.host().is_some(),
        "http" => matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        _ => false,
    };
    if !secure {
        return Err("That is not a Tonk invite link.".into());
    }
    let link = if parsed.path().starts_with("/@/") {
        if !shortcut_origin(&parsed, origin) {
            return Err("That is not a Tonk invite link.".into());
        }
        expand(link).await?
    } else {
        link.to_owned()
    };
    let invite = super::super::join::parse_invite(&link)
        .await
        .map_err(|failure| failure.kind().message().to_string())?;
    Offer::of(invite)
}

/// Hosts that serve Tonk's `/@/` shortcuts, over HTTPS on the default port.
pub const SHORTCUT_HOSTS: &[&str] = &["tonk.network", "tonk.foundation"];

/// Whether `link` is on an origin whose shortcuts this service may expand:
/// one of [`SHORTCUT_HOSTS`], or `origin`, the one this endpoint is served
/// at (which is how a staging or local deployment expands its own).
pub fn shortcut_origin(link: &url::Url, origin: Option<&str>) -> bool {
    let tonk = link.scheme() == "https"
        && link.port().is_none()
        && link
            .host_str()
            .is_some_and(|host| SHORTCUT_HOSTS.contains(&host));
    let own = origin
        .and_then(|origin| url::Url::parse(origin).ok())
        .is_some_and(|origin| origin.origin() == link.origin());
    tonk || own
}

/// Where a shortcut lands, with the link's fragment (its key) put back:
/// the fragment never leaves this host.
async fn expand(link: &str) -> Result<String, String> {
    let failed = || "Could not open the shortened link. Ask for the full one.".to_owned();
    let mut sent = url::Url::parse(link).map_err(|_| failed())?;
    sent.set_fragment(None);
    let landed = landing(sent.as_str()).await.ok_or_else(failed)?;
    tonk_invite::shortcut::resolve_location(link, &landed).map_err(|_| failed())
}

/// Where a `HEAD` of `url` lands once its redirects are followed.
#[cfg(not(target_arch = "wasm32"))]
async fn landing(url: &str) -> Option<String> {
    let response = reqwest::Client::new().head(url).send().await.ok()?;
    Some(response.url().to_string())
}

/// Where a `HEAD` of `url` lands once its redirects are followed, by the
/// global `fetch` (a Workers isolate has no window or service worker).
#[cfg(target_arch = "wasm32")]
async fn landing(url: &str) -> Option<String> {
    use wasm_bindgen::JsCast as _;
    let init = web_sys::RequestInit::new();
    init.set_method("HEAD");
    let request = web_sys::Request::new_with_str_and_init(url, &init).ok()?;
    let global = js_sys::global();
    let fetch: js_sys::Function = js_sys::Reflect::get(&global, &"fetch".into())
        .ok()?
        .dyn_into()
        .ok()?;
    let promise: js_sys::Promise = fetch.call1(&global, &request).ok()?.dyn_into().ok()?;
    let response: web_sys::Response = wasm_bindgen_futures::JsFuture::from(promise)
        .await
        .ok()?
        .dyn_into()
        .ok()?;
    Some(response.url())
}

/// What a join keeps in the agent space.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct GrantBody {
    /// The space.
    pub space: String,
    /// Its name, for the agent space's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Where it syncs.
    pub address: String,
    /// Each chain `space -> ... -> agent space`, a base64url container.
    pub chains: Vec<String>,
}

impl GrantBody {
    /// The body for `chains` that reach the space `offer` names.
    pub fn new(offer: &Offer, chains: &[DelegationChain]) -> Result<Self, String> {
        let chains = chains
            .iter()
            .map(|chain| {
                let bytes = Container::from(chain)
                    .encode(Tag::Base64Url)
                    .map_err(|error| error.to_string())?;
                String::from_utf8(bytes).map_err(|error| error.to_string())
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            space: offer.subject.to_string(),
            name: offer.name.clone(),
            address: offer.remote.to_string(),
            chains,
        })
    }

    /// The chains and directory entry, checked: every chain reaches
    /// `agent`, and grants the space named and no other.
    ///
    /// # Errors
    ///
    /// When a chain does not decode, is addressed elsewhere, or grants
    /// another space or the agent space itself.
    pub(crate) fn open(
        &self,
        agent: &Did,
    ) -> Result<(Vec<DelegationChain>, DirectoryEntry), String> {
        let space: Did = self
            .space
            .parse()
            .map_err(|_| "the space is not a DID".to_owned())?;
        if &space == agent {
            return Err("the agent space is not granted to itself".into());
        }
        if self.chains.is_empty() {
            return Err("no grants".into());
        }
        let mut chains = Vec::new();
        for encoded in &self.chains {
            let container = Container::decode(encoded.as_bytes())
                .map_err(|error| format!("a grant does not decode: {error}"))?;
            let chain = DelegationChain::try_from(container)
                .map_err(|error| format!("a grant is not a chain: {error}"))?;
            if chain.audience() != agent || chain.subject() != Some(&space) {
                return Err("a grant is not this space's to the agent".into());
            }
            chains.push(chain);
        }
        Ok((
            chains,
            DirectoryEntry {
                space,
                name: self.name.clone(),
                address: Some(self.address.clone()),
            },
        ))
    }
}

/// Tools appended to `tools/list`.
pub fn tools() -> Vec<Value> {
    let link = json!({
        "type": "string",
        "minLength": 1,
        "maxLength": MAX_LINK,
        "description": "The whole Tonk invite link the person pasted, including the part after #.",
    });
    vec![
        json!({
            "name": JOIN,
            "title": "Join a Tonk space",
            "description": "Join as this connection’s agent using the passlink the person gave you. \
                A read link grants read access and a write link grants read and write. \
                Show the receipt. You can leave with tonk_leave_space.",
            "inputSchema": {
                "type": "object",
                "properties": { "link": link },
                "required": ["link"],
                "additionalProperties": false,
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": true },
            "_meta": {
                "ui": { "resourceUri": CARD_URI },
                "openai/outputTemplate": CARD_URI,
                "openai/widgetAccessible": true,
            },
        }),
        json!({
            "name": ACCEPT,
            "title": "Accept a Tonk invite",
            "description": "Join the space with the access the person chose. Called by the card.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "link": link,
                    "access": { "type": "string", "enum": ["read", "write"] },
                },
                "required": ["link", "access"],
                "additionalProperties": false,
            },
            // Joining records a grant in the agent space and reaches the
            // space's own service; it adds access and removes nothing.
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "openWorldHint": true,
            },
            "_meta": {
                "ui": { "visibility": ["app"] },
                "openai/visibility": "private",
            },
        }),
    ]
}

/// Resources served by `resources/list`.
pub fn resources() -> Vec<Value> {
    vec![json!({
        "uri": CARD_URI,
        "name": "tonk-join",
        "title": "Join a Tonk space",
        "mimeType": CARD_MIME,
    })]
}

/// The `resources/read` result for `uri`, or `None` when it is not the
/// card. The card talks only to the host; from `origin`, the provider the
/// host reached, it loads nothing but Tonk's fonts.
pub fn read_resource(uri: &str, origin: &str) -> Option<Value> {
    if uri != CARD_URI {
        return None;
    }
    let origin = origin.trim_end_matches('/');
    Some(json!({
        "contents": [{
            "uri": CARD_URI,
            "mimeType": CARD_MIME,
            "text": super::in_agent::splice(CARD, origin),
            "_meta": {
                "ui": {
                    "csp": { "connectDomains": [], "resourceDomains": [origin] },
                    "prefersBorder": true,
                },
                "openai/widgetCSP": { "connect_domains": [], "resource_domains": [origin] },
            },
        }],
    }))
}

/// The result of the join tool `name`, or `None` when it is not one.
///
/// The link is read, and joined, by the agent space's own writer
/// ([`LINK_ROUTE`]): it reaches the access service the way every write
/// does, which a front serving a request the access service forwarded
/// cannot (its claim answered `404`).
pub async fn call<W: Writers>(
    name: &str,
    arguments: &Value,
    verified: &Verified,
    writers: &W,
    bearer: &str,
    mcp_session: &str,
    origin: &str,
) -> Option<Value> {
    if name != JOIN && name != ACCEPT {
        return None;
    }
    let Some(link) = arguments["link"].as_str() else {
        return Some(error("Provide the whole invite link as link."));
    };
    let access = if name == ACCEPT {
        match arguments["access"].as_str() {
            Some(access @ ("read" | "write")) => Some(access.to_owned()),
            _ => return Some(error("Choose read or write access.")),
        }
    } else {
        Some("offered".to_owned())
    };
    let agent = verified.agent().clone();
    let ask = |request: Request<Body>| writers.call(verified, bearer, mcp_session, &agent, request);
    let body = serde_json::to_string(&LinkRequest {
        link: link.to_owned(),
        access,
        origin: Some(origin.to_owned()),
    })
    .expect("a link request serializes");
    let request = Request::builder()
        .method(Method::POST)
        .uri(LINK_ROUTE)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .expect("static request");
    let response = ask(request).await;
    let offer: LinkAnswer = if response.status().is_success() {
        match answer(response).await {
            Ok(offer) => offer,
            Err(message) => return Some(error(&message)),
        }
    } else {
        // The writer's refusal is a sentence for the person.
        return Some(error(&refusal(response).await));
    };
    let label = offer
        .name
        .clone()
        .unwrap_or_else(|| "this space".to_owned());
    let Some(granted) = &offer.granted else {
        return Some(error("The writer did not confirm the join."));
    };
    Some(json!({
        "content": [{ "type": "text", "text": format!(
            "Joined {label} with {granted} access. Use space {}. To leave, use tonk_leave_space.",
            offer.space
        ) }],
        "structuredContent": { "space": offer.space, "name": offer.name, "access": granted },
        "isError": false,
    }))
}

/// What a front asks the agent space's writer about a link.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct LinkRequest {
    /// The link, as the person pasted it.
    pub link: String,
    /// `offered` to join at the verified link level, or an explicit
    /// `read` or `write` ceiling. Absent to only read
    /// what the link offers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
    /// The origin the asking endpoint is served at, whose `/@/` shortcuts
    /// may be expanded besides Tonk's own (see [`shortcut_origin`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

/// What the agent space's writer answers about a link.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct LinkAnswer {
    /// The space the link opens.
    pub space: String,
    /// Its name, as the invitation records it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether the link allows writing.
    pub write: bool,
    /// The access just granted, when the request asked to join.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted: Option<String>,
}

/// The reason a writer gives for refusing, as its `error`.
pub(super) async fn refusal(response: axum::http::Response<Body>) -> String {
    let body = response
        .into_body()
        .collect()
        .await
        .map(|body| body.to_bytes())
        .unwrap_or_default();
    serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|value| value["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "The agent's own space did not answer. Try again.".to_owned())
}

pub(super) async fn answer<T: serde::de::DeserializeOwned>(
    response: axum::http::Response<Body>,
) -> Result<T, String> {
    let status = response.status();
    let body = response
        .into_body()
        .collect()
        .await
        .map(|body| body.to_bytes())
        .unwrap_or_default();
    if !status.is_success() {
        let reason = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|value| value["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| String::from_utf8_lossy(&body).into_owned());
        return Err(format!("the agent's own space answered {status}: {reason}"));
    }
    serde_json::from_slice(&body).map_err(|error| error.to_string())
}

pub(super) fn error(message: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true,
    })
}

#[cfg(test)]
mod tests;
