//! MCP Events subscriptions ([`tonk_worker::events`]): one Durable Object
//! per subscription, named by its id, holding what it watches, the
//! connection it reads as, and the memos it has delivered.
//!
//! Subscribing verifies the callback with a signed challenge, then reads
//! the memos already mentioning the handle so only later ones are
//! delivered. An alarm then reads again every [`POLL`], as the connection
//! that subscribed (which rechecks its access each time), and posts each
//! memo it has not delivered as one signed event. A delivery that fails
//! is tried again on later polls, up to [`MAX_ATTEMPTS`]. The object
//! forgets everything when the subscription expires, is stopped, answers
//! `410`, or loses read access to its space.
//!
//! Deliveries leave through the Worker's own fetch: `https` only, no
//! redirects followed, and `global_fetch_strictly_public` keeps them off
//! private addresses.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::{Either, select};
use futures_util::lock::Mutex;
use serde_json::{Value, json};
use tonk_worker::events::{self, MAX_ATTEMPTS, Refusal, Subscription};
use tonk_worker::mcp::{McpEndpoint, PollError, SessionKey};
use tonk_worker::view::TicketKey;
use worker::{
    DurableObject, Env, Fetch, Headers, Method, Request, RequestInit, RequestRedirect, State,
    durable_object,
};

/// The binding the front reaches the subscriptions through.
const BINDING: &str = "EVENT_SUBSCRIPTION";

/// How often a subscription reads its space.
const POLL: Duration = Duration::from_secs(10);

/// How long a callback has to answer.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Whether this host publishes events: `MCP_EVENTS` is `on` and the
/// subscriptions' binding is there.
pub(crate) fn enabled(env: &Env) -> bool {
    env.var("MCP_EVENTS")
        .is_ok_and(|value| value.to_string() == "on")
        && env.durable_object(BINDING).is_ok()
}

/// The subscriptions, as the front reaches them.
pub(crate) struct DurableSubscriptions<'a> {
    pub env: &'a Env,
}

impl DurableSubscriptions<'_> {
    async fn send(&self, id: &str, path: &str, body: Value) -> worker::Result<worker::Response> {
        let mut init = RequestInit::new();
        init.with_method(Method::Post)
            .with_body(Some(body.to_string().into()));
        let request =
            Request::new_with_init(&format!("https://subscription.invalid/{path}"), &init)?;
        self.env
            .durable_object(BINDING)?
            .id_from_name(id)?
            .get_stub()?
            .fetch_with_request(request)
            .await
    }
}

#[async_trait(?Send)]
impl events::Subscriptions for DurableSubscriptions<'_> {
    async fn subscribe(
        &self,
        subscription: &Subscription,
        bearer: &str,
        session: &str,
    ) -> Result<(), Refusal> {
        let body = json!({ "subscription": subscription, "bearer": bearer, "session": session });
        let unavailable = |error: worker::Error| Refusal {
            reason: "unavailable".into(),
            message: format!("The subscription could not be kept: {error}"),
        };
        let mut response = self
            .send(&subscription.id, "subscribe", body)
            .await
            .map_err(unavailable)?;
        if response.status_code() == 200 {
            return Ok(());
        }
        let answer: Value = response.json().await.map_err(unavailable)?;
        Err(Refusal {
            reason: answer["reason"].as_str().unwrap_or("unavailable").into(),
            message: answer["message"].as_str().unwrap_or_default().into(),
        })
    }

    async fn unsubscribe(&self, id: &str) -> Result<(), String> {
        let response = self
            .send(id, "unsubscribe", json!({}))
            .await
            .map_err(|error| error.to_string())?;
        match response.status_code() {
            200 => Ok(()),
            status => Err(format!("The subscription answered {status}.")),
        }
    }
}

/// How a callback answered one post.
enum Posted {
    Status(u16, String),
    /// No answer: the reason, as `-32015` categorizes it.
    Failed(&'static str),
}

/// POST `body` to `subscription`'s callback as message `id`, signed.
async fn post(subscription: &Subscription, id: &str, body: &str) -> Posted {
    let Some(signed) = events::headers(subscription, id, events::unix_ms() / 1000, body) else {
        return Posted::Failed("bad_secret");
    };
    let headers = Headers::new();
    for (name, value) in signed {
        if headers.set(name, &value).is_err() {
            return Posted::Failed("bad_secret");
        }
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_redirect(RequestRedirect::Manual)
        .with_body(Some(body.into()));
    let Ok(request) = Request::new_with_init(&subscription.url, &init) else {
        return Posted::Failed("invalid_url");
    };
    let sent = std::pin::pin!(async {
        let mut response = Fetch::Request(request).send().await?;
        let status = response.status_code();
        let text = response.text().await.unwrap_or_default();
        Ok::<_, worker::Error>((status, text))
    });
    let deadline = std::pin::pin!(worker::Delay::from(TIMEOUT));
    match select(sent, deadline).await {
        Either::Left((Ok((status, text)), _)) => Posted::Status(status, text),
        Either::Left((Err(_), _)) => Posted::Failed("unreachable"),
        Either::Right(_) => Posted::Failed("timeout"),
    }
}

/// Send the callback a signed challenge; it must echo it back.
async fn verify_callback(subscription: &Subscription) -> Result<(), Refusal> {
    let challenge = events::nonce();
    let body = json!({ "type": "verification", "challenge": challenge }).to_string();
    let id = format!("msg_verification_{}", events::nonce());
    let refuse = |reason: &str, message: String| Refusal {
        reason: reason.into(),
        message,
    };
    match post(subscription, &id, &body).await {
        Posted::Status(status, text) if (200..300).contains(&status) => {
            let echoed = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|answer| answer["challenge"].as_str().map(str::to_owned))
                .unwrap_or_default();
            if events::same(&echoed, &challenge) {
                Ok(())
            } else {
                Err(refuse(
                    "challenge_failed",
                    "The callback did not echo the verification challenge.".into(),
                ))
            }
        }
        Posted::Status(status, _) => Err(refuse(
            "challenge_failed",
            format!("The callback answered the verification with {status}."),
        )),
        Posted::Failed(reason) => Err(refuse(
            reason,
            format!("The callback could not be verified ({reason})."),
        )),
    }
}

/// One subscription.
#[durable_object]
pub struct EventSubscriptionObject {
    state: State,
    env: Env,
    /// Subscribing, stopping and polling one at a time.
    lock: Mutex<()>,
}

/// What a subscription keeps beside itself.
const SUBSCRIPTION: &str = "subscription";
const BEARER: &str = "bearer";
const SESSION: &str = "session";
/// The memos already delivered, or given up on.
const SEEN: &str = "seen";
/// Failed deliveries so far, by memo.
const ATTEMPTS: &str = "attempts";

impl EventSubscriptionObject {
    /// Read the subscription's mentions as its connection.
    async fn poll(
        &self,
        subscription: &Subscription,
        bearer: &str,
        session: &str,
    ) -> Result<Vec<(String, Value)>, PollError> {
        let secret = self
            .env
            .secret("MCP_SESSION_SECRET")
            .map(|secret| secret.to_string())
            .map_err(|_| PollError::Failed("MCP_SESSION_SECRET unset".into()))?;
        let remote = crate::remote(&self.env)
            .ok_or_else(|| PollError::Failed("ACCESS_SERVICE_URL unset".into()))?;
        let key = SessionKey::derive(&secret);
        let tickets = TicketKey::derive(&secret);
        let writers = crate::DurableWriters {
            env: &self.env,
            remote,
        };
        let endpoint = McpEndpoint {
            origin: &subscription.origin,
            key: &key,
            tickets: &tickets,
            writers: &writers,
            events: &tonk_worker::telemetry::log,
            subscriptions: None,
        };
        endpoint.poll(subscription, bearer, session).await
    }

    async fn subscribe(&self, body: Value) -> worker::Result<worker::Response> {
        let storage = self.state.storage();
        let refused = |reason: &str, message: String| {
            worker::Response::from_json(&json!({ "reason": reason, "message": message }))
                .map(|response| response.with_status(422))
        };
        let (Ok(subscription), Some(bearer), Some(session)) = (
            serde_json::from_value::<Subscription>(body["subscription"].clone()),
            body["bearer"].as_str(),
            body["session"].as_str(),
        ) else {
            return refused("invalid", "A malformed subscription.".into());
        };
        let kept = storage.get::<Subscription>(SUBSCRIPTION).await?;
        // The id names the callback, so a kept subscription was verified
        // at this URL: a refresh is not challenged again.
        if kept.is_none() {
            if let Err(refusal) = verify_callback(&subscription).await {
                return refused(&refusal.reason, refusal.message);
            }
        }
        if storage.get::<Vec<String>>(SEEN).await?.is_none() {
            // Deliver only what is posted from now on.
            match self.poll(&subscription, bearer, session).await {
                Ok(events) => {
                    let seen: Vec<String> = events.into_iter().map(|(memo, _)| memo).collect();
                    storage.put(SEEN, &seen).await?;
                }
                Err(PollError::Refused(message) | PollError::Failed(message)) => {
                    return refused(
                        "space_unreadable",
                        format!("The space could not be read: {message}"),
                    );
                }
            }
        }
        storage.put(SUBSCRIPTION, &subscription).await?;
        storage.put(BEARER, bearer).await?;
        storage.put(SESSION, session).await?;
        storage.set_alarm(POLL).await?;
        worker::console_log!(
            "event subscription {}: watching @{} until {}",
            subscription.id,
            subscription.handle,
            events::iso(subscription.expires_ms)
        );
        worker::Response::from_json(&json!({ "ok": true }))
    }

    async fn stop(&self, why: &str) -> worker::Result<()> {
        worker::console_log!("event subscription stopped: {why}");
        let storage = self.state.storage();
        storage.delete_alarm().await?;
        storage.delete_all().await
    }

    async fn tick(&self) -> worker::Result<()> {
        let storage = self.state.storage();
        let Some(subscription) = storage.get::<Subscription>(SUBSCRIPTION).await? else {
            return Ok(());
        };
        if events::unix_ms() >= subscription.expires_ms {
            return self.stop("expired").await;
        }
        let bearer: String = storage.get(BEARER).await?.unwrap_or_default();
        let session: String = storage.get(SESSION).await?.unwrap_or_default();
        let mut seen: Vec<String> = storage.get(SEEN).await?.unwrap_or_default();
        let mut attempts: BTreeMap<String, u32> = storage.get(ATTEMPTS).await?.unwrap_or_default();
        match self.poll(&subscription, &bearer, &session).await {
            Ok(found) => {
                for (memo, event) in found {
                    if seen.contains(&memo) {
                        continue;
                    }
                    let id = event["eventId"].as_str().unwrap_or_default().to_owned();
                    let body = event.to_string();
                    match post(&subscription, &id, &body).await {
                        Posted::Status(status, _) if (200..300).contains(&status) => {
                            worker::console_log!(
                                "event subscription {}: delivered {id}",
                                subscription.id
                            );
                            attempts.remove(&memo);
                            seen.push(memo);
                        }
                        Posted::Status(410, _) => {
                            return self.stop("the callback answered 410").await;
                        }
                        // Too large: trying again sends the same bytes.
                        Posted::Status(413, _) => seen.push(memo),
                        failed => {
                            let reason = match failed {
                                Posted::Status(status, _) => format!("status {status}"),
                                Posted::Failed(reason) => reason.to_owned(),
                            };
                            let tries = attempts.entry(memo.clone()).or_default();
                            *tries += 1;
                            worker::console_error!(
                                "event subscription {}: {id} not delivered ({reason}), try {tries}",
                                subscription.id
                            );
                            if *tries >= MAX_ATTEMPTS {
                                attempts.remove(&memo);
                                seen.push(memo);
                            }
                        }
                    }
                }
            }
            Err(PollError::Refused(message)) => {
                return self.stop(&format!("no longer readable: {message}")).await;
            }
            Err(PollError::Failed(message)) => {
                worker::console_error!(
                    "event subscription {}: read failed: {message}",
                    subscription.id
                );
            }
        }
        storage.put(SEEN, &seen).await?;
        storage.put(ATTEMPTS, &attempts).await?;
        storage.set_alarm(POLL).await
    }
}

impl DurableObject for EventSubscriptionObject {
    fn new(state: State, env: Env) -> Self {
        Self {
            state,
            env,
            lock: Mutex::new(()),
        }
    }

    async fn fetch(&self, mut request: Request) -> worker::Result<worker::Response> {
        let _lock = self.lock.lock().await;
        match request.path().as_str() {
            "/subscribe" => {
                let body: Value = request.json().await?;
                self.subscribe(body).await
            }
            "/unsubscribe" => {
                self.stop("unsubscribed").await?;
                worker::Response::from_json(&json!({ "ok": true }))
            }
            _ => worker::Response::error("no such route", 404),
        }
    }

    async fn alarm(&self) -> worker::Result<worker::Response> {
        let _lock = self.lock.lock().await;
        if let Err(error) = self.tick().await {
            worker::console_error!("event subscription: {error}");
            // Keep watching; a storage error now may pass.
            self.state.storage().set_alarm(POLL).await?;
        }
        worker::Response::empty()
    }
}
