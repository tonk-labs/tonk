use super::*;

const SPACE: &str = "did:key:z6Mkvm9sz2z24nabxeAJNnzYXwSem8o5gmeqqdmZwLrdvNeT";
/// 24 bytes, base64.
const SECRET: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";

fn subscribe(arguments: Value, delivery: Value) -> Value {
    json!({ "name": MENTION_CREATED, "arguments": arguments, "delivery": delivery })
}

fn webhook() -> Value {
    json!({ "mode": "webhook", "url": "https://chatgpt.example/mcp-events/cb_1", "secret": SECRET })
}

#[test]
fn signs_as_standard_webhooks() {
    // The Standard Webhooks reference vector, checked with Python's hmac.
    assert_eq!(
        sign(
            SECRET,
            "msg_p5jXN8AQM9LWM0D4loKWxJek",
            1614265330,
            r#"{"test": 2432232314}"#
        )
        .as_deref(),
        Some("v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=")
    );
    assert_eq!(sign("MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw", "m", 1, "{}"), None);
}

#[test]
fn reads_a_subscription_request() {
    let request = parse(
        &subscribe(json!({ "space": SPACE, "handle": "@chatgpt" }), webhook()),
        true,
    )
    .unwrap();
    assert_eq!(request.handle, "chatgpt");
    assert_eq!(request.space.to_string(), SPACE);
    assert_eq!(request.secret.as_deref(), Some(SECRET));
    assert_eq!(request.ttl_ms, DEFAULT_TTL_MS);

    let id = |handle: &str| {
        let request = parse(
            &subscribe(json!({ "space": SPACE, "handle": handle }), webhook()),
            true,
        )
        .unwrap();
        subscription_id(&SPACE.parse().unwrap(), &request)
    };
    // `@x`, `id:x` and `x` are one subscription; another handle is another.
    assert_eq!(id("@chatgpt"), id("id:chatgpt"));
    assert_ne!(id("chatgpt"), id("chatgpt2"));

    // Unsubscribe sends no secret.
    let mut delivery = webhook();
    delivery.as_object_mut().unwrap().remove("secret");
    let request = parse(
        &subscribe(json!({ "space": SPACE, "handle": "chatgpt" }), delivery),
        false,
    )
    .unwrap();
    assert_eq!(request.secret, None);
}

#[test]
fn bounds_the_lifetime() {
    let with = |ttl: Value| {
        let mut params = subscribe(json!({ "space": SPACE, "handle": "a" }), webhook());
        params["ttlMs"] = ttl;
        parse(&params, true).map(|request| request.ttl_ms)
    };
    assert_eq!(with(Value::Null), Ok(MAX_TTL_MS));
    assert_eq!(with(json!(1)), Ok(MIN_TTL_MS));
    assert_eq!(with(json!(MAX_TTL_MS * 10)), Ok(MAX_TTL_MS));
    assert_eq!(with(json!(MIN_TTL_MS + 1)), Ok(MIN_TTL_MS + 1));
    assert!(with(json!("soon")).is_err());
}

#[test]
fn refuses_what_it_cannot_serve() {
    let refused = |params: Value| parse(&params, true).unwrap_err()["code"].clone();
    let args = json!({ "space": SPACE, "handle": "chatgpt" });
    let mut other = subscribe(args.clone(), webhook());
    other["name"] = json!("comment.created");
    assert_eq!(refused(other), json!(-32602));
    // A handle that could break out of the query.
    for handle in ["a\n  body: x", "a b", "-a", "", &"a".repeat(65)] {
        assert_eq!(
            refused(subscribe(
                json!({ "space": SPACE, "handle": handle }),
                webhook()
            )),
            json!(-32602),
            "{handle:?}"
        );
    }
    assert_eq!(
        refused(subscribe(
            json!({ "space": SPACE, "handle": "a", "extra": 1 }),
            webhook()
        )),
        json!(-32602)
    );
    assert_eq!(
        refused(subscribe(
            json!({ "space": "tonk-team", "handle": "a" }),
            webhook()
        )),
        json!(-32602)
    );
    for url in [
        "http://chatgpt.example/cb",
        "https://user:pw@chatgpt.example/cb",
        "https://chatgpt.example/cb#frag",
        "/cb",
    ] {
        let mut delivery = webhook();
        delivery["url"] = json!(url);
        assert_eq!(
            refused(subscribe(args.clone(), delivery)),
            json!(-32602),
            "{url}"
        );
    }
    // Missing prefix, not base64, 23 bytes, 65 bytes.
    for secret in [
        "MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw".to_owned(),
        "whsec_not base64!".to_owned(),
        format!("whsec_{}", STANDARD.encode([7u8; 23])),
        format!("whsec_{}", STANDARD.encode([7u8; 65])),
    ] {
        let mut delivery = webhook();
        delivery["secret"] = json!(secret);
        assert_eq!(
            refused(subscribe(args.clone(), delivery)),
            json!(-32602),
            "{secret}"
        );
    }
    let mut polling = webhook();
    polling["mode"] = json!("poll");
    assert_eq!(refused(subscribe(args, polling)), json!(-32602));
}

fn subscription() -> Subscription {
    Subscription {
        id: "sub_1".into(),
        space: SPACE.into(),
        handle: "chatgpt".into(),
        url: "https://chatgpt.example/cb".into(),
        secret: SECRET.into(),
        expires_ms: 0,
        origin: "https://tonk.example".into(),
    }
}

#[test]
fn turns_memos_into_events() {
    let long = "x".repeat(MAX_TEXT + 10);
    // As the worker answers `query`: a memo tagging two names comes back
    // once per name, and a memo without a passage has no quote.
    let answer = json!({
        "matches_after": [{
            "label": "memo/full",
            "results": [
                { "this": "note:a", "fields": {
                    "at": "2026-12-02T15:00:00Z", "author": "did:key:z6MkA", "name": "jack",
                    "body": "@chatgpt @gozala what does this mean?", "mention": "id:chatgpt",
                    "on": "did:key:z6MkDoc", "quote": "the passage" } },
                { "this": "note:a", "fields": {
                    "at": "2026-12-02T15:00:00Z", "author": "did:key:z6MkA", "name": "jack",
                    "body": "@chatgpt @gozala what does this mean?", "mention": "id:gozala",
                    "on": "did:key:z6MkDoc", "quote": "the passage" } },
                { "this": "note:b", "fields": {
                    "at": "2026-12-02T15:01:00Z", "author": "id:codex",
                    "body": long, "mention": "id:chatgpt", "on": "note:a" } },
                // Not a whole memo: skipped rather than sent half-empty.
                { "this": "note:c", "fields": { "body": "?" } },
            ],
        }],
    });
    let events = mentions(&answer, &subscription());
    assert_eq!(
        events
            .iter()
            .map(|(memo, _)| memo.as_str())
            .collect::<Vec<_>>(),
        ["note:a", "note:b"]
    );
    let (_, first) = &events[0];
    assert_eq!(first["name"], MENTION_CREATED);
    assert_eq!(first["timestamp"], "2026-12-02T15:00:00Z");
    assert_eq!(first["cursor"], Value::Null);
    assert_eq!(
        first["data"],
        json!({
            "space": SPACE, "handle": "chatgpt", "memo": "note:a", "on": "did:key:z6MkDoc",
            "author": "did:key:z6MkA", "author_name": "jack",
            "body": "@chatgpt @gozala what does this mean?", "quote": "the passage",
            "at": "2026-12-02T15:00:00Z",
            "url": format!("https://tonk.example/space/{SPACE}/memo/note:a"),
        })
    );
    let (_, second) = &events[1];
    assert!(second["data"].get("quote").is_none());
    assert!(second["data"].get("author_name").is_none());
    assert_eq!(
        second["data"]["body"].as_str().unwrap().chars().count(),
        MAX_TEXT + 1
    );
    // Stable across reads, distinct across memos and subscriptions.
    assert_eq!(
        mentions(&answer, &subscription())[0].1["eventId"],
        first["eventId"]
    );
    assert_ne!(first["eventId"], second["eventId"]);
    let mut other = subscription();
    other.id = "sub_2".into();
    assert_ne!(mentions(&answer, &other)[0].1["eventId"], first["eventId"]);
}

#[test]
fn delivery_headers_sign_the_body() {
    let body = r#"{"eventId":"evt_1"}"#;
    let headers = headers(&subscription(), "evt_1", 1614265330, body).unwrap();
    let get = |name: &str| {
        headers
            .iter()
            .find(|(header, _)| *header == name)
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(get("webhook-id"), Some("evt_1"));
    assert_eq!(get("webhook-timestamp"), Some("1614265330"));
    assert_eq!(get("x-mcp-subscription-id"), Some("sub_1"));
    assert_eq!(
        get("webhook-signature"),
        sign(SECRET, "evt_1", 1614265330, body).as_deref()
    );
}

#[test]
fn formats_utc_timestamps() {
    assert_eq!(iso(0), "1970-01-01T00:00:00Z");
    assert_eq!(iso(1_709_251_199_000), "2024-02-29T23:59:59Z");
    assert_eq!(iso(951_782_400_999), "2000-02-29T00:00:00Z");
}
