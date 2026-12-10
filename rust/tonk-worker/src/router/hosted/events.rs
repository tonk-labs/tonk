//! MCP Events on `/mcp`: `mention.created`, so a client such as a
//! ChatGPT Work chat can subscribe to the memos that mention a handle in
//! a space, and be woken by a signed webhook when one is posted.
//!
//! The protocol is OpenAI's MCP Events (the draft MCP triggers-and-events
//! extension, webhook delivery only): `events/list`, `events/subscribe`
//! and `events/unsubscribe`, each delivery one JSON event signed with
//! Standard Webhooks under the secret the subscriber supplied.
//!
//! A mention is a memo with `memo/mention` naming `id:<handle>`: what the
//! prose editor writes when someone highlights a passage and tags a name,
//! and what an agent writes with `memo/post`. Nothing in a space announces
//! a new one, so a subscription watches by reading: it queries the
//! space's memos that mention its handle as the connection that
//! subscribed, which also rechecks that connection's access on every
//! read, and delivers each memo it has not delivered before. Where it
//! runs and how often is the host's (see [`Subscriptions`]).
//!
//! An event carries the memo, what it is on, its author, its text and the
//! passage it quotes, as data. The subscriber reads more, and replies on
//! the memo, with the ordinary tools.

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use dialog_varsig::Did;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2_0_10::Sha256;

/// The one event this endpoint publishes.
pub const MENTION_CREATED: &str = "mention.created";

/// How long a subscription lasts when the subscriber names no lifetime.
pub const DEFAULT_TTL_MS: u64 = 24 * 60 * 60 * 1000;
/// The longest lifetime granted, also for a request without expiry.
pub const MAX_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// The shortest, so a subscriber does not refresh in a tight loop.
pub const MIN_TTL_MS: u64 = 5 * 60 * 1000;

/// Deliveries of one event tried before it is given up.
pub const MAX_ATTEMPTS: u32 = 8;

/// The longest body or quote an event carries, in characters. The
/// subscriber reads the whole memo with `tonk_query`.
const MAX_TEXT: usize = 2000;

/// The JSON-RPC error for a callback that failed verification.
pub const CALLBACK_ENDPOINT_ERROR: i64 = -32015;

/// `events/list`.
pub fn definitions() -> Value {
    json!({
        "events": [{
            "name": MENTION_CREATED,
            "description": "Someone posted a memo in a Tonk space that mentions the handle: a \
                comment on a document, often on a highlighted passage, a reply, or a note \
                tagging the handle. Read the memo and what it is on with tonk_query; reply \
                with a memo/post whose `on` is the memo.",
            "delivery": ["webhook"],
            "inputSchema": {
                "type": "object",
                "properties": {
                    "space": {
                        "type": "string",
                        "pattern": "^did:key:[A-Za-z0-9]+$",
                        "description": "The space to watch: an exact subject from tonk_list_spaces.",
                    },
                    "handle": {
                        "type": "string",
                        "pattern": "^@?[A-Za-z0-9][A-Za-z0-9._-]{0,63}$",
                        "description": "The name a mention tags, as in @chatgpt or id:chatgpt.",
                    },
                },
                "required": ["space", "handle"],
                "additionalProperties": false,
            },
            "payloadSchema": {
                "type": "object",
                "properties": {
                    "space": { "type": "string", "description": "The space the memo is in." },
                    "handle": { "type": "string", "description": "The handle it mentions." },
                    "memo": { "type": "string", "description": "The memo's entity." },
                    "on": { "type": "string", "description": "What the memo is on: a document, another memo, any entity." },
                    "author": { "type": "string", "description": "Who wrote it." },
                    "author_name": { "type": "string", "description": "Their member name, when they have one." },
                    "body": { "type": "string", "description": "What the memo says, as Markdown." },
                    "quote": { "type": "string", "description": "The passage it is anchored to, when it has one." },
                    "at": { "type": "string", "description": "When it was written, ISO 8601." },
                    "url": { "type": "string", "description": "The memo's page." },
                },
                "required": ["space", "handle", "memo", "on", "author", "body", "at", "url"],
                "additionalProperties": false,
            },
        }],
    })
}

/// A subscription as the host keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Subscription {
    /// Derived from who subscribed and to what ([`subscription_id`]).
    pub id: String,
    /// The space watched, as a DID.
    pub space: String,
    /// The handle, without `@` or `id:`.
    pub handle: String,
    /// The callback URL deliveries go to.
    pub url: String,
    /// The `whsec_` signing secret the subscriber supplied.
    pub secret: String,
    /// When delivery stops, in Unix milliseconds.
    pub expires_ms: u64,
    /// The origin `/mcp` is served at, for the memo's page.
    pub origin: String,
}

/// An `events/subscribe` or `events/unsubscribe` request, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// The space to watch.
    pub space: Did,
    /// The handle, without `@` or `id:`.
    pub handle: String,
    /// The callback URL deliveries go to.
    pub url: String,
    /// The signing secret; `events/unsubscribe` sends none.
    pub secret: Option<String>,
    /// The lifetime to grant, already bounded.
    pub ttl_ms: u64,
}

fn invalid(message: impl Into<String>) -> Value {
    json!({ "code": -32602, "message": message.into() })
}

/// Check the params of `events/subscribe` (`subscribe`) or
/// `events/unsubscribe`, answering the JSON-RPC error to send otherwise.
pub fn parse(params: &Value, subscribe: bool) -> Result<Request, Value> {
    if params["name"] != MENTION_CREATED {
        return Err(invalid(format!(
            "Unknown event; this server publishes `{MENTION_CREATED}`."
        )));
    }
    let arguments = params["arguments"]
        .as_object()
        .ok_or_else(|| invalid("`arguments` must be an object with `space` and `handle`."))?;
    if let Some(other) = arguments
        .keys()
        .find(|key| *key != "space" && *key != "handle")
    {
        return Err(invalid(format!("Unknown argument `{other}`.")));
    }
    let space = arguments
        .get("space")
        .and_then(Value::as_str)
        .and_then(|space| space.parse::<Did>().ok())
        .ok_or_else(|| invalid("`space` must be a space DID from tonk_list_spaces."))?;
    let handle = arguments
        .get("handle")
        .and_then(Value::as_str)
        .and_then(handle)
        .ok_or_else(|| {
            invalid("`handle` must be a name such as `chatgpt`: letters, digits, `.`, `_` or `-`.")
        })?;
    let delivery = &params["delivery"];
    if delivery["mode"] != "webhook" {
        return Err(invalid("Only webhook delivery is served."));
    }
    let url = delivery["url"]
        .as_str()
        .filter(|url| callback(url))
        .ok_or_else(|| {
            invalid(
                "`delivery.url` must be an absolute HTTPS URL without credentials or a fragment.",
            )
        })?
        .to_owned();
    let secret = if subscribe {
        let secret = delivery["secret"]
            .as_str()
            .filter(|secret| key(secret).is_some_and(|key| (24..=64).contains(&key.len())))
            .ok_or_else(|| {
                invalid("`delivery.secret` must be `whsec_` and base64 of 24 to 64 bytes.")
            })?;
        Some(secret.to_owned())
    } else {
        None
    };
    let ttl_ms = match params.get("ttlMs") {
        None => DEFAULT_TTL_MS,
        // No expiry was asked for; a finite one is granted.
        Some(Value::Null) => MAX_TTL_MS,
        Some(ttl) => ttl
            .as_u64()
            .ok_or_else(|| invalid("`ttlMs` must be a whole number of milliseconds."))?
            .clamp(MIN_TTL_MS, MAX_TTL_MS),
    };
    Ok(Request {
        space,
        handle,
        url,
        secret,
        ttl_ms,
    })
}

/// A handle as a mention names it (`id:<handle>`), from `@name`, `id:name`
/// or `name`.
fn handle(raw: &str) -> Option<String> {
    let name = raw
        .strip_prefix('@')
        .or_else(|| raw.strip_prefix("id:"))
        .unwrap_or(raw);
    let mut bytes = name.bytes();
    let first = bytes.next()?;
    let valid = name.len() <= 64
        && first.is_ascii_alphanumeric()
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    valid.then(|| name.to_owned())
}

/// Whether `url` may receive deliveries: absolute HTTPS with a host, no
/// credentials and no fragment. Which addresses it may resolve to is the
/// host's fetch's to enforce.
fn callback(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
    })
}

/// The HMAC key a `whsec_` secret encodes.
fn key(secret: &str) -> Option<Vec<u8>> {
    STANDARD
        .decode(secret.strip_prefix("whsec_")?)
        .ok()
        .filter(|key| !key.is_empty())
}

/// The subscription a request names for the connection whose agent space
/// is `agent`: one per agent, callback, event and arguments, so asking
/// again refreshes it.
pub fn subscription_id(agent: &Did, request: &Request) -> String {
    let mut hasher = blake3::Hasher::new_derive_key("tonk 2026-12-02 mcp event subscription v1");
    for part in [
        agent.to_string().as_str(),
        request.url.as_str(),
        MENTION_CREATED,
        &request.space.to_string(),
        &request.handle,
    ] {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    format!("sub_{}", &hasher.finalize().to_hex()[..32])
}

/// The Standard Webhooks signature of `body` sent as message `id` at
/// `timestamp` (Unix seconds): `v1,` and the base64 HMAC-SHA256 of
/// `{id}.{timestamp}.{body}` under the secret's key.
pub fn sign(secret: &str, id: &str, timestamp: u64, body: &str) -> Option<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(&key(secret)?).ok()?;
    mac.update(format!("{id}.{timestamp}.").as_bytes());
    mac.update(body.as_bytes());
    Some(format!(
        "v1,{}",
        STANDARD.encode(mac.finalize().into_bytes())
    ))
}

/// The headers a delivery of `body` as message `id` carries.
pub fn headers(
    subscription: &Subscription,
    id: &str,
    timestamp: u64,
    body: &str,
) -> Option<Vec<(&'static str, String)>> {
    Some(vec![
        ("content-type", "application/json".to_owned()),
        ("webhook-id", id.to_owned()),
        ("webhook-timestamp", timestamp.to_string()),
        (
            "webhook-signature",
            sign(&subscription.secret, id, timestamp, body)?,
        ),
        ("x-mcp-subscription-id", subscription.id.clone()),
    ])
}

/// The query for the memos that mention `handle`, as `tonk_query` takes
/// it. `handle` is one [`parse`] accepted, so it needs no quoting.
///
/// The memo schema is a space's own (no library component ships it), so
/// the query declares the attributes it reads instead of naming a concept
/// the space may lack: a space without memos answers none rather than an
/// error. A query commits nothing, the declaration included.
pub fn query(handle: &str) -> String {
    format!(
        "concept!: &mention-watch
  description: A memo that mentions a name, as an event subscription reads it.
  with:
    mention: {{ description: Names the memo mentions., the: xyz.tonk.memo/mention, as: entity, pick: :all }}
    at: {{ description: When it was written., the: xyz.tonk.memo/at, as: text }}
    author: {{ description: Who wrote it., the: xyz.tonk.memo/author, as: entity }}
    body: {{ description: What it says., the: xyz.tonk.memo/body, as: text }}
    on: {{ description: What it is on., the: xyz.tonk.memo/on, as: entity }}
  maybe:
    name: {{ description: The author's member name., the: xyz.tonk.memo/author-name, as: text }}
    quote: {{ description: The passage it quotes., the: xyz.tonk.memo/quote, as: text }}

mention-watch:
  this: ?memo
  mention: id:{handle}
  at: ?at
  author: ?author
  body: ?body
  on: ?on
  name: ?name
  quote: ?quote
"
    )
}

/// The events for the memos in `answer`, a worker answer to [`query`],
/// each with its memo: one per memo, whatever its other mentions, with
/// an id that stays the same on every read.
pub fn mentions(answer: &Value, subscription: &Subscription) -> Vec<(String, Value)> {
    let mut events: Vec<(String, Value)> = Vec::new();
    let results = answer["matches_after"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|block| block["results"].as_array().into_iter().flatten());
    for result in results {
        let Some(memo) = result["this"].as_str() else {
            continue;
        };
        if events.iter().any(|(seen, _)| seen == memo) {
            continue;
        }
        let fields = &result["fields"];
        let text = |name: &str| fields[name].as_str().map(str::to_owned);
        let (Some(on), Some(author), Some(body), Some(at)) =
            (text("on"), text("author"), text("body"), text("at"))
        else {
            continue;
        };
        let mut data = json!({
            "space": subscription.space,
            "handle": subscription.handle,
            "memo": memo,
            "on": on,
            "author": author,
            "body": clip(&body),
            "at": at,
            "url": format!("{}/space/{}/memo/{memo}", subscription.origin, subscription.space),
        });
        if let Some(name) = text("name") {
            data["author_name"] = json!(name);
        }
        if let Some(quote) = text("quote") {
            data["quote"] = json!(clip(&quote));
        }
        let event = json!({
            "eventId": event_id(&subscription.id, memo),
            "name": MENTION_CREATED,
            "timestamp": at,
            "data": data,
            "cursor": null,
        });
        events.push((memo.to_owned(), event));
    }
    events
}

/// The id of the event for `memo` on subscription `id`, the same on every
/// delivery attempt.
fn event_id(subscription: &str, memo: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(subscription.as_bytes());
    hasher.update(b"\0");
    hasher.update(memo.as_bytes());
    format!("evt_{}", &hasher.finalize().to_hex()[..32])
}

fn clip(text: &str) -> String {
    match text.char_indices().nth(MAX_TEXT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// A fresh single-use value: a verification challenge, or the id of the
/// message that carries one.
pub fn nonce() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

/// Whether `a` and `b` are equal, in time independent of where they
/// differ.
pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

/// Unix milliseconds `ms` as an ISO 8601 UTC timestamp.
pub fn iso(ms: u64) -> String {
    let secs = ms / 1000;
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// Wall-clock time in Unix milliseconds.
pub fn unix_ms() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        js_sys::Date::now() as u64
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }
}

/// Why a subscription was not accepted: a categorized `reason` (such as
/// `challenge_failed` or `timeout`) and a message.
#[derive(Debug, Clone, PartialEq)]
pub struct Refusal {
    /// The category, sent as the error's `data.reason`.
    pub reason: String,
    /// What went wrong, for the subscriber.
    pub message: String,
}

/// Where subscriptions live and run.
#[async_trait(?Send)]
pub trait Subscriptions {
    /// Verify `subscription`'s callback unless it is already verified,
    /// then store it, or refresh the one with its id, and start watching
    /// as the connection `bearer` and its MCP session `session`. A new
    /// subscription delivers only memos posted after it starts.
    async fn subscribe(
        &self,
        subscription: &Subscription,
        bearer: &str,
        session: &str,
    ) -> Result<(), Refusal>;

    /// Stop the subscription `id`; stopping one that does not exist
    /// succeeds.
    async fn unsubscribe(&self, id: &str) -> Result<(), String>;
}

#[cfg(test)]
mod tests;
