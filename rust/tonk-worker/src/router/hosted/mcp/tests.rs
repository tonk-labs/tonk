use std::collections::BTreeMap as Map;

use dialog_credentials::{Ed25519Signer, Signer};
use dialog_ucan_core::subject::Subject as UcanSubject;
use dialog_ucan_core::time::Timestamp;
use dialog_ucan_core::{Container, DelegationBuilder, DelegationChain, Tag};
use dialog_varsig::Principal as _;
use ipld_core::ipld::Ipld;
use tonk_identity::agent::{
    AGENT_SESSION_TOKEN, AGENT_SESSION_TOKEN_VERSION, TOKEN_SEED, TOKEN_TYPE, TOKEN_VERSION,
    issue_agent_session, issue_agent_session_with_grants, mint_agent_session,
};
use zeroize::Zeroizing;

use super::*;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use wasm_bindgen_test::wasm_bindgen_test_configure;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
wasm_bindgen_test_configure!(run_in_service_worker);

const ORIGIN: &str = "https://tonk.example";

fn home() -> url::Url {
    url::Url::parse("https://tonk.example/ucan/").unwrap()
}

/// `space -> device -> agent` for each command: the shape the approval
/// retains in the agent space, one chain per storage scope. The leaf
/// expires at `expires` (Unix seconds) when given.
async fn grants(
    space: &Ed25519Signer,
    agent: &Did,
    verbs: &[&str],
    expires: Option<u64>,
    home: Option<&url::Url>,
) -> Vec<DelegationChain> {
    let device = Ed25519Signer::generate().await.unwrap();
    let mut chains = Vec::new();
    for verb in verbs {
        for (kind, item) in [
            ("memory", "cell"),
            ("archive", "block"),
            ("archive", "blob"),
        ] {
            let command: Vec<String> = vec!["use".into(), (*verb).into(), kind.into(), item.into()];
            let root = DelegationBuilder::new()
                .issuer(Signer::from(space.clone()))
                .audience(&device.did())
                .subject(UcanSubject::Specific(space.did()))
                .command(command.clone())
                .try_build()
                .await
                .unwrap();
            let leaf = DelegationBuilder::new()
                .issuer(Signer::from(device.clone()))
                .audience(agent)
                .subject(UcanSubject::Specific(space.did()))
                .command(command);
            let leaf = match home {
                Some(home) => leaf.meta(tonk_invite::home_address_meta(home)),
                None => leaf,
            };
            let leaf = match expires {
                Some(at) => leaf
                    .expiration(Timestamp::try_from(at as i128).unwrap())
                    .try_build()
                    .await
                    .unwrap(),
                None => leaf.try_build().await.unwrap(),
            };
            chains.push(DelegationChain::try_from(vec![root, leaf]).unwrap());
        }
    }
    chains
}

/// A token for a new session of `agent`: the powerline and the seed.
async fn token(agent: &Ed25519Signer, home: &url::Url) -> String {
    issue_agent_session(agent.clone(), home)
        .await
        .unwrap()
        .token
}

/// Writers that answer the agent space's grants with `access` and must
/// never be reached for anything else.
struct Granting {
    agent: Did,
    access: AgentAccess,
}

impl Writers for Granting {
    async fn call(
        &self,
        _verified: &Verified,
        _bearer: &str,
        _mcp_session: &str,
        space: &Did,
        request: Request<Body>,
    ) -> Response<Body> {
        assert_eq!(space, &self.agent, "a refused call reached a writer");
        assert_eq!(
            request.uri().path(),
            ACCESS_ROUTE,
            "a refused call reached a writer"
        );
        rpc(StatusCode::OK, serde_json::to_value(&self.access).unwrap())
    }
}

/// Writers that must never be reached.
struct Unreachable;

impl Writers for Unreachable {
    async fn call(
        &self,
        _verified: &Verified,
        _bearer: &str,
        _mcp_session: &str,
        _space: &Did,
        _request: Request<Body>,
    ) -> Response<Body> {
        panic!("a refused call reached a writer")
    }
}

fn rpc_request(bearer: Option<&str>, session: Option<&str>, body: Value) -> Request<Body> {
    let mut request = Request::builder()
        .method(Method::POST)
        .uri("/mcp")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(bearer) = bearer {
        request = request.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    }
    if let Some(session) = session {
        request = request.header(MCP_SESSION_HEADER, session);
    }
    request.body(Body::from(body.to_string())).unwrap()
}

async fn answer(response: Response<Body>) -> (StatusCode, Value) {
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

fn initialize() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "0" },
        },
    })
}

fn endpoint<'a, W: Writers>(
    key: &'a SessionKey,
    tickets: &'a crate::router::hosted::view::TicketKey,
    writers: &'a W,
) -> McpEndpoint<'a, W> {
    fn ignore(_: &ToolEvent) {}
    recording(key, tickets, writers, &ignore)
}

/// [`endpoint`], handing each tool call's event to `events`.
fn recording<'a, W: Writers>(
    key: &'a SessionKey,
    tickets: &'a crate::router::hosted::view::TicketKey,
    writers: &'a W,
    events: telemetry::Sink<'a>,
) -> McpEndpoint<'a, W> {
    McpEndpoint {
        origin: ORIGIN,
        key,
        tickets,
        writers,
        events,
        subscriptions: None,
    }
}

/// Events an endpoint handed its sink.
#[derive(Default)]
struct Events(std::cell::RefCell<Vec<ToolEvent>>);

impl Events {
    fn sink(&self) -> impl Fn(&ToolEvent) + '_ {
        |event| self.0.borrow_mut().push(event.clone())
    }

    fn only(&self) -> ToolEvent {
        let events = self.0.borrow();
        assert_eq!(events.len(), 1, "{events:?}");
        events[0].clone()
    }

    fn last(&self) -> ToolEvent {
        self.0.borrow().last().cloned().expect("an event")
    }
}

/// A `tools/call` request.
fn tool_request(bearer: &str, session: &str, name: &str, arguments: Value) -> Request<Body> {
    rpc_request(
        Some(bearer),
        Some(session),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        }),
    )
}

async fn assert_unauthorized<W: Writers>(endpoint: &McpEndpoint<'_, W>, bearer: Option<&str>) {
    let response = endpoint
        .serve(rpc_request(bearer, None, initialize()))
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.headers()[header::WWW_AUTHENTICATE],
        "Bearer resource_metadata=\"https://tonk.example/.well-known/oauth-protected-resource/mcp\""
    );
}

/// Open an MCP session on `endpoint` with `bearer`: its id.
async fn connect<W: Writers>(endpoint: &McpEndpoint<'_, W>, bearer: &str) -> String {
    let response = endpoint
        .serve(rpc_request(Some(bearer), None, initialize()))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    response.headers()[MCP_SESSION_HEADER]
        .to_str()
        .unwrap()
        .to_owned()
}

/// Call a tool: its text and whether it is an error.
async fn call_tool<W: Writers>(
    endpoint: &McpEndpoint<'_, W>,
    bearer: &str,
    session: &str,
    name: &str,
    arguments: Value,
) -> (String, bool) {
    let call = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    });
    let (status, body) = answer(
        endpoint
            .serve(rpc_request(Some(bearer), Some(session), call))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    (text, body["result"]["isError"] == json!(true))
}

/// The agent space alone, as its writer answers it.
fn own(agent: &Did) -> AgentAccess {
    let mut access = AgentAccess::default();
    access.spaces.insert(
        agent.to_string(),
        SpaceAccess {
            agent: true,
            read: true,
            write: true,
            name: Some("Claude".into()),
            ..SpaceAccess::default()
        },
    );
    access
}

#[dialog_common::test]
async fn the_manuals_it_names_are_resources_it_serves() {
    let listed = guide_resources();
    assert_eq!(listed.len(), guide::TOPICS.len());
    for resource in &listed {
        let uri = resource["uri"].as_str().unwrap();
        let read = read_guide(uri).unwrap();
        assert!(!read["contents"][0]["text"].as_str().unwrap().is_empty());
    }
    assert!(read_guide("tonk://guide/missing").is_none());
    let said = instructions("https://tonk.example/");
    assert!(said.starts_with("# Working with Tonk"));
    assert!(said.contains("Tonk at https://tonk.example."));
    assert!(said.contains("`tonk_open_space` shows a route"));
    assert!(!said.contains("{origin}"));
    // Each operation the instructions describe is its own tool: they
    // never send the agent to a key command through tonk_evaluate.
    for command in crate::router::hosted::propose::KEY_COMMANDS {
        assert!(!said.contains(command), "the instructions name {command}");
    }
    let agent = read_guide("tonk://guide/agent").unwrap();
    assert_eq!(agent["contents"][0]["text"], HOSTED);
    let answer = json!({ "revision_before": [1, 2], "revision_after": [3], "matches": [] });
    assert_eq!(without_revisions(answer), json!({ "matches": [] }));
}

#[dialog_common::test]
async fn a_worker_answer_reads_as_notation_with_its_next_page() {
    let body = json!({
        "revision_before": null,
        "revision_after": null,
        "matches_before": [],
        "matches_after": [{
            "label": "person",
            "results": [{ "this": "did:key:zHj", "fields": { "name": "Alice" }, "transient": false }],
        }],
        "commits": { "claims": 0, "entities": {} },
        "page": { "rows": 1, "next": "abc" },
    })
    .to_string();
    let text = notation(body.as_bytes(), false).unwrap();
    assert!(text.contains("Alice"), "{text}");
    assert!(!text.trim_start().starts_with('{'), "{text}");
    assert!(text.ends_with("cursor: \"abc\"\n"), "{text}");
    assert!(notation(b"not json", false).is_none());
}

#[dialog_common::test]
async fn an_empty_write_says_it_wrote_nothing() {
    let answer = |claims: u64| {
        json!({
            "revision_before": null,
            "revision_after": null,
            "matches_before": [],
            "matches_after": [{
                "label": "person",
                "results": [
                    { "this": "did:key:zHj", "fields": { "name": "Alice" }, "transient": false },
                    { "this": "did:key:zHk", "fields": { "name": "Bob" }, "transient": false },
                ],
            }],
            "commits": { "claims": claims, "entities": {} },
        })
        .to_string()
    };
    let read = notation(answer(0).as_bytes(), false).unwrap();
    assert!(read.contains("Alice") && read.contains("Bob"), "{read}");
    assert!(!read.contains("Nothing was written"), "{read}");

    let pasted = notation(answer(0).as_bytes(), true).unwrap();
    assert!(pasted.contains("Nothing was written"), "{pasted}");
    let wrote = notation(answer(2).as_bytes(), true).unwrap();
    assert!(!wrote.contains("Nothing was written"), "{wrote}");
}

#[dialog_common::test]
async fn a_missing_or_malformed_token_is_unauthorized() {
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let endpoint = endpoint(&key, &tickets, &Unreachable);
    assert_unauthorized(&endpoint, None).await;
    assert_unauthorized(&endpoint, Some("not-a-token")).await;
    assert_unauthorized(&endpoint, Some("Cxyz")).await;
}

#[dialog_common::test]
async fn a_token_whose_powerline_is_addressed_elsewhere_is_unauthorized() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let seed = Zeroizing::new(rand::random::<[u8; 32]>());
    let session = Ed25519Signer::import(&*seed).await.unwrap();
    let other = Ed25519Signer::generate().await.unwrap();
    // The powerline names another key than the one the seed derives.
    let powerline = mint_agent_session(agent, &other.did(), &home())
        .await
        .unwrap();
    let meta = Map::from([
        (
            TOKEN_TYPE.to_owned(),
            Ipld::String(AGENT_SESSION_TOKEN.to_owned()),
        ),
        (
            TOKEN_VERSION.to_owned(),
            Ipld::Integer(AGENT_SESSION_TOKEN_VERSION.into()),
        ),
        (TOKEN_SEED.to_owned(), Ipld::Bytes(seed.to_vec())),
    ]);
    // The outer hop has to follow the powerline's audience to form a
    // chain at all, so `other` signs it, about itself.
    let outer = DelegationBuilder::new()
        .issuer(Signer::from(other.clone()))
        .audience(&other.did())
        .subject(UcanSubject::Specific(other.did()))
        .command(vec![])
        .meta(meta)
        .try_build()
        .await
        .unwrap();
    let forged = String::from_utf8(
        Container::from(&powerline.push(outer).unwrap())
            .encode(Tag::Base64Url)
            .unwrap(),
    )
    .unwrap();
    assert_ne!(session.did(), other.did());

    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let endpoint = endpoint(&key, &tickets, &Unreachable);
    assert_unauthorized(&endpoint, Some(&forged)).await;
}

/// A grant a token still carries (the shape of an older approval) opens
/// nothing: access is what the agent space holds.
#[dialog_common::test]
async fn a_grant_in_the_token_opens_no_space() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let space = Ed25519Signer::generate().await.unwrap();
    let carried = grants(&space, &agent.did(), &["get", "put"], None, None).await;
    let bearer = issue_agent_session_with_grants(agent.clone(), &home(), &carried)
        .await
        .unwrap()
        .token;
    let writers = Granting {
        agent: agent.did(),
        access: own(&agent.did()),
    };
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let endpoint = endpoint(&key, &tickets, &writers);
    let session = connect(&endpoint, &bearer).await;

    for tool in ["tonk_query", "tonk_evaluate"] {
        let (text, error) = call_tool(
            &endpoint,
            &bearer,
            &session,
            tool,
            json!({ "space": space.did().to_string(), "document": "x: {}" }),
        )
        .await;
        assert!(error, "{tool} on an ungranted space: {text}");
        assert!(text.contains("has no access"), "{text}");
    }
    let (text, error) = call_tool(
        &endpoint,
        &bearer,
        &session,
        "tonk_create_space",
        json!({"name":"No permission"}),
    )
    .await;
    assert!(error && text.contains("Reconnect"), "{text}");
    let (text, error) =
        call_tool(&endpoint, &bearer, &session, "tonk_list_spaces", json!({})).await;
    assert!(!error, "{text}");
    let listed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(listed["spaces"].as_array().unwrap().len(), 1, "{listed}");
}

#[dialog_common::test]
async fn the_list_puts_home_first_with_names_and_expiry() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let notes = Ed25519Signer::generate().await.unwrap().did();
    let plans = Ed25519Signer::generate().await.unwrap().did();
    let gone = Ed25519Signer::generate().await.unwrap().did();
    let mut access = own(&agent.did());
    access.spaces.insert(
        notes.to_string(),
        SpaceAccess {
            read: true,
            name: Some("Notes".into()),
            expires: Some(1_801_079_968),
            ..SpaceAccess::default()
        },
    );
    access.spaces.insert(
        plans.to_string(),
        SpaceAccess {
            read: true,
            write: true,
            ..SpaceAccess::default()
        },
    );
    access.spaces.insert(
        gone.to_string(),
        SpaceAccess {
            lapsed: 1,
            ..SpaceAccess::default()
        },
    );
    let writers = Granting {
        agent: agent.did(),
        access,
    };
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let endpoint = endpoint(&key, &tickets, &writers);
    let bearer = token(&agent, &home()).await;
    let session = connect(&endpoint, &bearer).await;

    let (text, error) =
        call_tool(&endpoint, &bearer, &session, "tonk_list_spaces", json!({})).await;
    assert!(!error, "{text}");
    let listed: Value = serde_json::from_str(&text).unwrap();
    let spaces = listed["spaces"].as_array().unwrap();
    assert_eq!(spaces.len(), 3, "a lapsed space is not listed: {listed}");
    assert_eq!(spaces[0]["subject"], json!(agent.did().to_string()));
    assert_eq!(spaces[0]["home"], json!(true));
    assert_eq!(spaces[0]["access"], json!("write"));
    assert_eq!(spaces[0]["name"], json!("Claude"));
    assert!(spaces[0]["about"].is_string());
    let entry = |did: &Did| {
        spaces
            .iter()
            .find(|entry| entry["subject"] == json!(did.to_string()))
            .unwrap()
            .clone()
    };
    assert_eq!(
        entry(&notes),
        json!({
            "subject": notes.to_string(),
            "access": "read",
            "name": "Notes",
            "expires": "2027-01-27T19:59:28Z",
        })
    );
    assert_eq!(
        entry(&plans),
        json!({ "subject": plans.to_string(), "access": "write" })
    );

    // The lapsed space is named by the error a call on it gets.
    let (text, error) = call_tool(
        &endpoint,
        &bearer,
        &session,
        "tonk_query",
        json!({ "space": gone.to_string(), "document": "x: {}" }),
    )
    .await;
    assert!(error);
    assert!(text.contains("has lapsed"), "{text}");
}

#[dialog_common::test]
fn a_space_mounts_at_its_recorded_address() {
    let configured = "https://tonk.example/ucan/";
    for named in [
        "https://tonk.example/ucan/",
        "https://tonk.example/other/ucan/",
        "https://tonk.network/ucan/",
        "https://tonk.example:8443/ucan/",
        "http://127.0.0.1:8787/ucan/",
        "http://localhost:8787/ucan/",
    ] {
        assert_eq!(mount_address(Some(named), configured), named, "{named}");
    }
    for unusable in [
        "http://tonk.example/ucan/",
        "file:///etc/passwd",
        "not a url",
    ] {
        assert_eq!(
            mount_address(Some(unusable), configured),
            configured,
            "{unusable}"
        );
    }
    assert_eq!(mount_address(None, configured), configured);
}

#[dialog_common::test]
fn session_ids_bind_to_their_token() {
    let key = SessionKey::derive("secret");
    let token = [1u8; 32];
    let other = [2u8; 32];
    let id = key.mint(&token);
    assert!(key.verify(&token, &id));
    assert!(!key.verify(&other, &id), "another token's id");
    assert!(
        !SessionKey::derive("another secret").verify(&token, &id),
        "another host's id"
    );
    assert!(!key.verify(&token, "made-up"));
    assert_ne!(key.mint(&token), id, "each initialize mints a new id");
}

/// Directory review reads every tool's title and hints from `tools/list`,
/// app-only tools included: a tool without them is taken to be a
/// destructive write.
#[dialog_common::test]
async fn every_listed_tool_has_a_title_and_annotations() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let bearer = token(&agent, &home()).await;
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let endpoint = endpoint(&key, &tickets, &Unreachable);
    let session = connect(&endpoint, &bearer).await;

    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
    let (status, body) = answer(
        endpoint
            .serve(rpc_request(Some(&bearer), Some(&session), list))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let tools = body["result"]["tools"].as_array().unwrap();
    for tool in tools {
        let name = &tool["name"];
        assert!(
            tool["title"]
                .as_str()
                .is_some_and(|title| !title.is_empty()),
            "{name} has no title"
        );
        let hints = &tool["annotations"];
        assert!(hints["readOnlyHint"].is_boolean(), "{name}: readOnlyHint");
        assert!(hints["openWorldHint"].is_boolean(), "{name}: openWorldHint");
        // The MCP spec reads destructiveHint only when readOnlyHint is
        // false, but ChatGPT's app review wants it stated on every tool.
        assert!(
            hints["destructiveHint"].is_boolean(),
            "{name}: destructiveHint"
        );
    }
    let evaluate = tools
        .iter()
        .find(|tool| tool["name"] == "tonk_evaluate")
        .unwrap();
    assert_eq!(evaluate["annotations"]["destructiveHint"], true);
}

#[dialog_common::test]
async fn a_session_id_of_another_token_is_refused() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let first = token(&agent, &home()).await;
    let second = token(&agent, &home()).await;
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let endpoint = endpoint(&key, &tickets, &Unreachable);
    let session = connect(&endpoint, &first).await;

    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
    let (status, body) = answer(
        endpoint
            .serve(rpc_request(Some(&first), Some(&session), list.clone()))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // In catalog order, which is not this list's.
    let mut names: Vec<&str> = body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "tonk_create_share_link",
            "tonk_create_space",
            "tonk_create_space_confirm",
            "tonk_evaluate",
            "tonk_guide",
            "tonk_join_accept",
            "tonk_join_space",
            "tonk_leave_space",
            "tonk_list_spaces",
            "tonk_open_space",
            "tonk_outline",
            "tonk_proposal_apply",
            "tonk_proposal_dismiss",
            "tonk_query",
            "tonk_remove_member",
            "tonk_rename_space",
            "tonk_view_access"
        ]
    );

    let (status, _) = answer(
        endpoint
            .serve(rpc_request(Some(&second), Some(&session), list.clone()))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = answer(endpoint.serve(rpc_request(Some(&first), None, list)).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[dialog_common::test]
async fn evaluate_on_a_read_grant_is_refused_before_any_writer() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let space = Ed25519Signer::generate().await.unwrap();
    let mut access = own(&agent.did());
    access.spaces.insert(
        space.did().to_string(),
        SpaceAccess {
            read: true,
            grants: vec!["bafy-read".into()],
            ..SpaceAccess::default()
        },
    );
    let writers = Granting {
        agent: agent.did(),
        access,
    };
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let endpoint = endpoint(&key, &tickets, &writers);
    let bearer = token(&agent, &home()).await;
    let session = connect(&endpoint, &bearer).await;

    // `Granting` panics on any call but the agent space's grants, so the
    // refusal reached no writer of the space.
    let (text, error) = call_tool(
        &endpoint,
        &bearer,
        &session,
        "tonk_evaluate",
        json!({ "space": space.did().to_string(), "document": "x!: {}" }),
    )
    .await;
    assert!(error);
    assert!(text.contains("only read"), "{text}");
}

/// Call a tool: its whole result.
async fn call_result<W: Writers>(
    endpoint: &McpEndpoint<'_, W>,
    bearer: &str,
    session: &str,
    name: &str,
    arguments: Value,
) -> Value {
    let call = json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    });
    let (status, body) = answer(
        endpoint
            .serve(rpc_request(Some(bearer), Some(session), call))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["result"].clone()
}

#[dialog_common::test]
async fn evaluate_offers_to_confirm_first_and_draws_its_result_in_the_card() {
    let evaluate = tools()
        .into_iter()
        .find(|tool| tool["name"] == "tonk_evaluate")
        .unwrap();
    assert_eq!(
        evaluate["inputSchema"]["properties"]["confirm"]["type"],
        "boolean"
    );
    assert_eq!(
        evaluate["_meta"]["ui"]["resourceUri"],
        super::super::card::CARD_URI
    );
    assert_eq!(evaluate["_meta"]["openai/widgetAccessible"], true);
    // The model can ask to leave, share, rename or remove a member. Only
    // the card can answer.
    for tool in super::super::propose::tools() {
        if [
            super::super::propose::LEAVE,
            super::super::propose::SHARE,
            super::super::propose::RENAME,
            super::super::propose::REMOVE_MEMBER,
        ]
        .contains(&tool["name"].as_str().unwrap_or_default())
        {
            assert_eq!(
                tool["_meta"]["ui"]["resourceUri"],
                super::super::card::CARD_URI
            );
            assert_eq!(tool["annotations"]["readOnlyHint"], true, "{tool}");
            continue;
        }
        assert_eq!(tool["_meta"]["ui"]["visibility"], json!(["app"]), "{tool}");
        assert_eq!(tool["_meta"]["openai/visibility"], "private", "{tool}");
    }
}

#[dialog_common::test]
async fn a_refused_write_is_a_tell_with_a_role_only_where_the_space_is_open() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let shelf = Ed25519Signer::generate().await.unwrap();
    let elsewhere = Ed25519Signer::generate().await.unwrap();
    let mut access = own(&agent.did());
    access.spaces.insert(
        shelf.did().to_string(),
        SpaceAccess {
            read: true,
            name: Some("Shelf".into()),
            grants: vec!["bafy-read".into()],
            ..SpaceAccess::default()
        },
    );
    let writers = Granting {
        agent: agent.did(),
        access,
    };
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let endpoint = endpoint(&key, &tickets, &writers);
    let bearer = token(&agent, &home()).await;
    let session = connect(&endpoint, &bearer).await;

    for (space, confirm) in [(&shelf, false), (&shelf, true)] {
        let result = call_result(
            &endpoint,
            &bearer,
            &session,
            "tonk_evaluate",
            json!({ "space": space.did().to_string(), "document": "x!: {}", "confirm": confirm }),
        )
        .await;
        assert_eq!(result["isError"], true);
        let card = &result["structuredContent"]["card"];
        assert_eq!(card["kind"], "tell", "{result}");
        assert_eq!(card["label"], "read only in Shelf");
        assert_eq!(card["role"], "read");
        assert_eq!(card["space"]["name"], "Shelf");
        assert_eq!(card["agent"]["name"], "Claude");
    }

    let result = call_result(
        &endpoint,
        &bearer,
        &session,
        "tonk_evaluate",
        json!({ "space": elsewhere.did().to_string(), "document": "x!: {}" }),
    )
    .await;
    let card = &result["structuredContent"]["card"];
    assert_eq!(card["label"], "no access to this space", "{result}");
    assert!(card.get("role").is_none(), "{card}");

    // An answer to a proposal is checked the same way, before any writer.
    let result = call_result(
        &endpoint,
        &bearer,
        &session,
        "tonk_proposal_apply",
        json!({ "space": shelf.did().to_string(), "id": "held" }),
    )
    .await;
    assert_eq!(result["isError"], true);
    assert_eq!(
        result["structuredContent"]["card"]["label"],
        "read only in Shelf"
    );
}

#[cfg(all(feature = "integration-tests", not(target_arch = "wasm32")))]
mod against_a_service {
    //! The endpoint over real space writers and a native access service:
    //! the MCP smoke test. In the Host Worker the same endpoint runs over
    //! Durable Objects, each holding one of these writers.
    //!
    //! Grants live in the agent space, retained there the way the
    //! approval retains them; the tokens carry only the powerline.

    use std::collections::HashMap;
    use std::sync::Arc;

    use dialog_common::helpers::Provisionable as _;
    use tonk_access_service::helpers::AccessServiceAddress;

    use super::super::super::access::DirectoryEntry;
    use super::super::super::{SpaceWriter, WriterSession};
    use super::*;

    /// An address on another origin than the configured service.
    const FOREIGN: &str = "https://elsewhere.example/ucan/";

    /// What `core.yaml` declares for `tonk/rename-repository`.
    const RENAME_SCHEMA: &str = "concept!: &tonk/repository
  this: tonk:repository
  description: A repository
  with:
    name:
      description: The name
      the: xyz.tonk.repo/name
      as: text
attribute!: &rename-repository/subject
  description: The repository being renamed.
  the: xyz.tonk.rename-repository/subject
  as: entity
attribute!: &rename-repository/name
  description: The new name.
  the: xyz.tonk.rename-repository/name
  as: text
command!: &tonk/rename-repository
  description: Rename the repository.
  with:
    subject: rename-repository/subject
    name: rename-repository/name
rule!:
  description: Renames the repository from a rename-repository command
  assert!: tonk/repository
  when:
    - assert: tonk/rename-repository
      where:
        subject: ?this
        name: ?name
";

    const SCHEMA: &str = "attribute!: &mcp-note-title
  description: Title
  the: mcp.note/title
  as: text
concept!: &mcp-note
  description: A note
  with:
    title: mcp-note-title
";

    /// One writer per space and writer DID, as the Durable Objects are.
    struct NativeWriters {
        pending:
            tokio::sync::Mutex<HashMap<Did, crate::router::hosted::creation::PendingCreations>>,
        remote: url::Url,
        open: tokio::sync::Mutex<HashMap<String, Arc<SpaceWriter>>>,
        /// Each space a writer opened for, and where it mounted it.
        mounts: tokio::sync::Mutex<Vec<(Did, String)>>,
    }

    impl NativeWriters {
        async fn writer(
            &self,
            session: &WriterSession,
            space: &Did,
            remote: &str,
        ) -> Arc<SpaceWriter> {
            let mut open = self.open.lock().await;
            let name = format!(
                "{space}/{}",
                blake3::hash(&*super::super::super::writer_seed(
                    &session.seed,
                    &session.mcp_session
                ))
            );
            match open.get(&name) {
                Some(writer) => writer.clone(),
                None => {
                    let mount = url::Url::parse(remote).unwrap();
                    let writer = Arc::new(
                        SpaceWriter::open(&scratch_root(), session, space, &mount)
                            .await
                            .unwrap(),
                    );
                    self.mounts
                        .lock()
                        .await
                        .push((space.clone(), remote.to_owned()));
                    open.insert(name, writer.clone());
                    writer
                }
            }
        }
    }

    impl Writers for NativeWriters {
        async fn call(
            &self,
            verified: &Verified,
            _bearer: &str,
            mcp_session: &str,
            space: &Did,
            request: Request<Body>,
        ) -> Response<Body> {
            let session = verified.writer_session(mcp_session);
            // As the Host Worker does: the grant's home, or the configured
            // service.
            let named = request
                .headers()
                .get(ADDRESS_HEADER)
                .and_then(|address| address.to_str().ok());
            let remote = mount_address(named, self.remote.as_str());
            let writer = self.writer(&session, space, &remote).await;
            let (parts, body) = request.into_parts();
            if parts.uri.path() == ACCESS_ROUTE {
                return match writer.agent_access().await {
                    Ok(access) => rpc(StatusCode::OK, serde_json::to_value(access).unwrap()),
                    // As the Host Worker does: an upstream refusal keeps
                    // its status and code.
                    Err(crate::TonkWorkerError::Upstream {
                        status,
                        code: Some(code),
                        message,
                    }) => rpc(
                        StatusCode::from_u16(status).unwrap(),
                        json!({ "error": message, "code": code }),
                    ),
                    Err(error) => plain(StatusCode::BAD_GATEWAY, &error.to_string()),
                };
            }
            if parts.uri.path() == crate::router::hosted::join::LINK_ROUTE {
                let body = body.collect().await.unwrap().to_bytes();
                let request = serde_json::from_slice(&body).unwrap();
                return match writer.join_link(&request).await {
                    Ok(answer) => rpc(StatusCode::OK, serde_json::to_value(answer).unwrap()),
                    Err(error) => rpc(StatusCode::UNPROCESSABLE_ENTITY, json!({"error":error})),
                };
            }
            if parts.uri.path() == crate::router::hosted::creation::CREATE_ROUTE {
                let body = body.collect().await.unwrap().to_bytes();
                let request = serde_json::from_slice(&body).unwrap();
                let decision = {
                    let mut pending = self.pending.lock().await;
                    let cards = pending.entry(writer.did().clone()).or_default();
                    match cards.decide(request, dialog_ucan_core::time::Timestamp::now().to_unix())
                    {
                        Ok(decision) => decision,
                        Err(reason) => {
                            return rpc(StatusCode::UNPROCESSABLE_ENTITY, json!({"error":reason}));
                        }
                    }
                };
                return match writer.create_space(&self.remote, decision).await {
                    Ok(answer) => rpc(StatusCode::OK, answer),
                    Err(error) => rpc(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        json!({"error":error.to_string()}),
                    ),
                };
            }
            let grants: Vec<String> = parts
                .headers
                .get(GRANTS_HEADER)
                .and_then(|grants| grants.to_str().ok())
                .map(|grants| grants.split(',').map(str::to_owned).collect())
                .unwrap_or_default();
            if let Err(error) = writer.admit(&grants).await {
                return plain(StatusCode::BAD_GATEWAY, &error.to_string());
            }
            let routed = |uri: &str, body: Body| {
                Request::builder()
                    .method(Method::POST)
                    .uri(uri)
                    .header(header::CONTENT_TYPE, "text/plain")
                    .body(body)
                    .unwrap()
            };
            let id = |body: &[u8]| {
                serde_json::from_slice::<Value>(body).unwrap()["id"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            };
            match parts.uri.path() {
                "/api/query" => writer.read(routed("/evaluate?transact=false", body)).await,
                "/api/evaluate" => writer.write(routed("/evaluate?transact=true", body)).await,
                path if path == crate::router::hosted::propose::PROPOSE_ROUTE => {
                    let body = body.collect().await.unwrap().to_bytes();
                    writer
                        .propose(String::from_utf8(body.to_vec()).unwrap())
                        .await
                }
                path if path == crate::router::hosted::propose::APPLY_ROUTE => {
                    let body = body.collect().await.unwrap().to_bytes();
                    writer.apply(&id(&body)).await
                }
                path if path == crate::router::hosted::propose::DISMISS_ROUTE => {
                    let body = body.collect().await.unwrap().to_bytes();
                    writer.dismiss(&id(&body))
                }
                path if path == crate::router::hosted::propose::SHARE_ROUTE => {
                    writer.propose_passlink()
                }
                path if path == crate::router::hosted::propose::LEAVE_ROUTE => {
                    let body = body.collect().await.unwrap().to_bytes();
                    writer.propose_leave(&body)
                }
                other => panic!("no writer route {other}"),
            }
        }
    }

    fn scratch_root() -> String {
        std::env::temp_dir()
            .join(format!("mcp-test-{}", rand::random::<u64>()))
            .to_string_lossy()
            .into_owned()
    }

    /// The session of a space's own key, as a writer of that space acts
    /// with: what the space's owner writes through here.
    async fn owner(space: &Ed25519Signer, remote: &url::Url, name: &str) -> WriterSession {
        let seed = Zeroizing::new(rand::random::<[u8; 32]>());
        let key = Ed25519Signer::import(&*seed).await.unwrap();
        let powerline = tonk_identity::delegation::mint_addressed_device_delegation(
            space.clone(),
            &key.did(),
            remote,
        )
        .await
        .unwrap();
        WriterSession {
            seed,
            powerline,
            mcp_session: name.to_owned(),
            home: remote.clone(),
        }
    }

    /// Write `documents` into `space` as its owner.
    async fn seed(space: &Ed25519Signer, remote: &url::Url, documents: &[String]) {
        let session = owner(space, remote, "seed").await;
        let writer = SpaceWriter::open(&scratch_root(), &session, &space.did(), remote)
            .await
            .unwrap();
        for document in documents {
            let response = writer
                .write(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/evaluate?transact=true")
                        .header(header::CONTENT_TYPE, "text/plain")
                        .body(Body::from(document.clone()))
                        .unwrap(),
                )
                .await;
            assert!(
                response.status().is_success(),
                "seed: {}",
                response.status()
            );
        }
        writer.close().await;
    }

    /// Grant `agent` `verbs` on `space`, named `name`, as the approval
    /// does: the chains, carrying `home` in their signed meta, retained in
    /// the agent space with a directory entry naming `address`, through a
    /// writer of the agent space of its own.
    async fn approve(
        agent: &Ed25519Signer,
        remote: &url::Url,
        space: &Ed25519Signer,
        verbs: &[&str],
        name: Option<&str>,
        home: Option<&url::Url>,
        address: &str,
    ) -> Vec<DelegationChain> {
        let chains = grants(space, &agent.did(), verbs, None, home).await;
        let session = owner(agent, remote, "approval").await;
        let writer = SpaceWriter::open(&scratch_root(), &session, &agent.did(), remote)
            .await
            .unwrap();
        writer
            .approve(
                &chains,
                &[DirectoryEntry {
                    space: space.did(),
                    name: name.map(str::to_owned),
                    address: Some(address.to_owned()),
                }],
            )
            .await
            .unwrap();
        writer.close().await;
        chains
    }

    struct Client<'a> {
        endpoint: &'a McpEndpoint<'a, NativeWriters>,
        bearer: String,
        session: String,
    }

    impl<'a> Client<'a> {
        async fn connect(endpoint: &'a McpEndpoint<'a, NativeWriters>, bearer: String) -> Self {
            let session = super::connect(endpoint, &bearer).await;
            let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
            let response = endpoint
                .serve(rpc_request(Some(&bearer), Some(&session), initialized))
                .await;
            assert_eq!(response.status(), StatusCode::ACCEPTED);
            Self {
                endpoint,
                bearer,
                session,
            }
        }

        /// Call a tool: its whole result.
        async fn result(&self, name: &str, arguments: Value) -> Value {
            let call = json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": name, "arguments": arguments },
            });
            let (status, body) = answer(
                self.endpoint
                    .serve(rpc_request(Some(&self.bearer), Some(&self.session), call))
                    .await,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body["result"].clone()
        }

        /// Call a tool: its result and whether it is an error.
        async fn call(&self, name: &str, arguments: Value) -> (Value, bool) {
            let (text, error) =
                call_tool(self.endpoint, &self.bearer, &self.session, name, arguments).await;
            let value = serde_json::from_str(&text).unwrap_or(json!(text));
            (value, error)
        }
    }

    #[dialog_common::test]
    async fn an_approved_passlink_opens_the_granted_space() {
        use crate::router::hosted::{join, propose};
        let service = AccessServiceAddress::start(Default::default())
            .await
            .unwrap();
        let agent = Ed25519Signer::generate().await.unwrap();
        let space = Ed25519Signer::generate().await.unwrap();
        let remote = url::Url::parse(&service.address.ucan_endpoint()).unwrap();
        for did in [agent.did(), space.did()] {
            service
                .address
                .provision_subject(did.as_ref())
                .await
                .unwrap();
        }
        approve(
            &agent,
            &remote,
            &space,
            &["get", "put"],
            Some("Notes"),
            Some(&remote),
            remote.as_str(),
        )
        .await;
        let writers = NativeWriters {
            pending: Default::default(),
            remote: remote.clone(),
            open: Default::default(),
            mounts: Default::default(),
        };
        let key = SessionKey::derive("test");
        let tickets = crate::router::hosted::view::TicketKey::derive("test");
        let endpoint = endpoint(&key, &tickets, &writers);
        let bearer = token(&agent, &remote).await;
        let client = Client::connect(&endpoint, bearer.clone()).await;
        let args = json!({"space":space.did()});
        assert_eq!(
            client.result(propose::SHARE, args.clone()).await["isError"],
            true
        );
        let expires = Timestamp::try_from(i128::from(Timestamp::now().to_unix() + 3600)).unwrap();
        let grant = DelegationChain::new(
            DelegationBuilder::new()
                .issuer(Signer::from(space.clone()))
                .audience(&agent.did())
                .subject(UcanSubject::Specific(space.did()))
                .command(vec!["use".into()])
                .meta(tonk_invite::home_address_meta(&remote))
                .expiration(expires)
                .try_build()
                .await
                .unwrap(),
        );
        let own = owner(&agent, &remote, "share-approval").await;
        let approval = SpaceWriter::open(&scratch_root(), &own, &agent.did(), &remote)
            .await
            .unwrap();
        approval.approve(&[grant], &[]).await.unwrap();
        approval.close().await;
        let proposal = client.result(propose::SHARE, args).await;
        assert_eq!(proposal["isError"], false, "{proposal}");
        assert!(proposal["_meta"]["passlink"].is_null());
        let answer = proposal["structuredContent"]["card"]["answers"][1]["arguments"].clone();
        let other_connection = Client::connect(&endpoint, token(&agent, &remote).await).await;
        assert_eq!(
            other_connection
                .result(propose::APPLY, answer.clone())
                .await["isError"],
            true
        );
        let card = Client::connect(&endpoint, bearer).await;
        let result = card.result(propose::APPLY, answer.clone()).await;
        assert_eq!(result["isError"], false, "{}", result["content"]);
        let link = result["_meta"]["passlink"].as_str().unwrap();
        assert!(!result["content"].to_string().contains(link));
        assert!(!result["structuredContent"].to_string().contains(link));
        let offer = join::read_link(link, None).await.unwrap();
        assert_eq!(offer.subject, space.did());
        assert!(offer.write);
        let recipient = Ed25519Signer::generate().await.unwrap();
        let grants = offer
            .grant(
                &recipient.did(),
                tonk_invite::connection::AgentAccess::ReadWrite,
                Timestamp::now(),
            )
            .await
            .unwrap();
        assert!(
            grants
                .iter()
                .all(|chain| chain.expiration() == Some(expires))
        );
        assert_eq!(card.result(propose::APPLY, answer).await["isError"], true);
        // A different account's agent redeems the bearer through MCP and writes.
        service
            .address
            .provision_subject(recipient.did().as_ref())
            .await
            .unwrap();
        let guest = Client::connect(&endpoint, token(&recipient, &remote).await).await;
        let joined = guest.result(join::JOIN, json!({"link":link})).await;
        assert_eq!(joined["isError"], false, "{}", joined["content"]);
        let saved = guest
            .result(
                "tonk_evaluate",
                json!({"space":space.did(),"document":SCHEMA}),
            )
            .await;
        assert_eq!(saved["isError"], false, "{}", saved["content"]);
        let leaving = guest
            .result(propose::LEAVE, json!({"space":space.did()}))
            .await;
        assert_eq!(leaving["isError"], false, "{leaving}");
        let action = &leaving["structuredContent"]["card"]["answers"][1];
        assert_eq!(action["tool"], propose::APPLY);
        assert_eq!(action["arguments"]["leave"], space.did().to_string());
        let left = guest
            .result(propose::APPLY, action["arguments"].clone())
            .await;
        assert_eq!(left["isError"], false, "{left}");
        let refused = guest
            .result(
                "tonk_evaluate",
                json!({"space":space.did(),"document":SCHEMA}),
            )
            .await;
        assert_eq!(refused["isError"], true, "{refused}");
        service.stop().await.unwrap();
    }

    /// How long after a revocation the agent may still be answered. The
    /// same budgets as the hosted-agent e2e (`REVOKE_BUDGET` and
    /// `LINK_REVOKE_BUDGET` in `tests/e2e/hosted-agent/agent.test.mjs`):
    /// the two run one scenario and must agree.
    const REVOKE_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);
    const LINK_REVOKE_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

    /// How the person takes a grant away.
    #[derive(Clone, Copy, Debug)]
    enum Revocation {
        /// A grant this profile issued: revoked at the access service.
        AtTheService,
        /// A grant joined from a share link: dropped from the agent space
        /// only, as `agents::revoke` does.
        FromTheAgentSpace,
    }

    /// Call a tool built by `arguments` (given the attempt's number) until
    /// the agent is refused, from `since` for at most `budget`: how long
    /// that took, and the refusal's event.
    async fn refused_within(
        client: &Client<'_>,
        events: &Events,
        name: &str,
        arguments: impl Fn(usize) -> Value,
        since: std::time::Instant,
        budget: std::time::Duration,
    ) -> (std::time::Duration, ToolEvent) {
        for attempt in 0.. {
            let (result, error) = client.call(name, arguments(attempt)).await;
            let elapsed = since.elapsed();
            // Past the budget fails whether or not this call was refused:
            // a refusal that arrives late is a late revocation.
            assert!(
                elapsed <= budget,
                "{name} was {} {elapsed:?} after the revocation (budget {budget:?}): {result}",
                if error {
                    "refused only"
                } else {
                    "still answered"
                },
            );
            if error {
                println!("{name} refused: {result}");
                return (elapsed, events.last());
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        unreachable!()
    }

    /// The person takes the agent's read and write grant away, `how`, and
    /// both its reads and its writes on the space are refused within
    /// `budget`: the scenario the hosted-agent e2e runs on a preview.
    async fn revoking_refuses_reads_and_writes(how: Revocation, budget: std::time::Duration) {
        let service = AccessServiceAddress::start(Default::default())
            .await
            .unwrap();
        let agent = Ed25519Signer::import(&rand::random::<[u8; 32]>())
            .await
            .unwrap();
        let notes = Ed25519Signer::generate().await.unwrap();
        for subject in [agent.did(), notes.did()] {
            service
                .address
                .provision_subject(subject.as_ref())
                .await
                .unwrap();
        }
        let remote = url::Url::parse(&service.address.ucan_endpoint()).unwrap();
        let chains = approve(
            &agent,
            &remote,
            &notes,
            &["get", "put"],
            Some("Notes"),
            None,
            remote.as_str(),
        )
        .await;

        let writers = NativeWriters {
            pending: Default::default(),
            remote: remote.clone(),
            open: Default::default(),
            mounts: Default::default(),
        };
        let events = Events::default();
        let sink = events.sink();
        let key = SessionKey::derive("test");
        let tickets = crate::router::hosted::view::TicketKey::derive("test");
        let endpoint = recording(&key, &tickets, &writers, &sink);
        let client = Client::connect(&endpoint, token(&agent, &remote).await).await;
        let subject = notes.did().to_string();
        let read = |_: usize| json!({ "space": subject, "document": "concept:\n" });
        let run: u64 = rand::random();
        let write = |attempt: usize| {
            json!({
                "space": subject,
                "document": format!(
                    "mcp-note!:\n  this: urn:mcp:{run}:{attempt}\n  title: \"probe {attempt}\"\n"
                ),
            })
        };
        // Answered before, so a refusal after is the revocation's.
        let (result, error) = client
            .call(
                "tonk_evaluate",
                json!({ "space": subject, "document": SCHEMA }),
            )
            .await;
        assert!(!error, "evaluate before the revocation: {result}");
        let (result, error) = client.call("tonk_query", read(0)).await;
        assert!(!error, "query before the revocation: {result}");

        let since = std::time::Instant::now();
        match how {
            Revocation::AtTheService => {
                for chain in &chains {
                    let leaf = crate::router::revoke_invite::leaf_cid(chain).unwrap();
                    let revocation = tonk_identity::revocation::mint_root_revocation(
                        notes.clone(),
                        chain,
                        &leaf,
                    )
                    .await
                    .unwrap();
                    crate::router::http::post_cbor(&remote, &revocation)
                        .await
                        .unwrap();
                }
            }
            Revocation::FromTheAgentSpace => {
                let session = owner(&agent, &remote, "withdrawal").await;
                let writer = SpaceWriter::open(&scratch_root(), &session, &agent.did(), &remote)
                    .await
                    .unwrap();
                writer.withdraw(&chains).await.unwrap();
                writer.close().await;
            }
        }

        for (name, arguments) in [
            ("tonk_query", &read as &dyn Fn(usize) -> Value),
            ("tonk_evaluate", &write),
        ] {
            let (elapsed, refused) =
                refused_within(&client, &events, name, arguments, since, budget).await;
            println!("{how:?}: {name} refused {elapsed:?} after the revocation");
            assert_eq!(refused.outcome, telemetry::Outcome::Refused, "{refused:?}");
            assert!(
                matches!(
                    refused.kind.as_deref(),
                    Some("credential_revoked" | "access_denied" | "no_access")
                ),
                "{name} refused for another reason: {refused:?}"
            );
        }
    }

    #[dialog_common::test]
    async fn revoking_an_approved_grant_refuses_reads_and_writes_within_the_budget() {
        revoking_refuses_reads_and_writes(Revocation::AtTheService, REVOKE_BUDGET).await;
    }

    #[dialog_common::test]
    async fn revoking_a_share_link_grant_refuses_reads_and_writes_within_the_budget() {
        revoking_refuses_reads_and_writes(Revocation::FromTheAgentSpace, LINK_REVOKE_BUDGET).await;
    }

    #[dialog_common::test]
    async fn grants_in_the_agent_space_open_its_spaces() {
        let service = AccessServiceAddress::start(Default::default())
            .await
            .unwrap();
        let agent = Ed25519Signer::import(&rand::random::<[u8; 32]>())
            .await
            .unwrap();
        let notes = Ed25519Signer::generate().await.unwrap();
        let shelf = Ed25519Signer::generate().await.unwrap();
        for subject in [agent.did(), notes.did(), shelf.did()] {
            service
                .address
                .provision_subject(subject.as_ref())
                .await
                .unwrap();
        }
        let remote = url::Url::parse(&service.address.ucan_endpoint()).unwrap();
        // Notes lives on another service, as a space homed on another
        // deployment does: its grant says so.
        let other = AccessServiceAddress::start(Default::default())
            .await
            .unwrap();
        other
            .address
            .provision_subject(notes.did().as_ref())
            .await
            .unwrap();
        let notes_home = url::Url::parse(&other.address.ucan_endpoint()).unwrap();
        let run: u64 = rand::random();
        let note = |label: &str| {
            format!("mcp-note!:\n  this: urn:mcp:{run}:{label}\n  title: \"note {label}\"\n")
        };
        let find =
            |label: &str| format!("mcp.note:\n  this: urn:mcp:{run}:{label}\n  title: ?title\n");
        // The shelf holds a note before the agent is let in.
        seed(&shelf, &remote, &[SCHEMA.to_owned(), note("shelved")]).await;
        approve(
            &agent,
            &remote,
            &notes,
            &["get", "put"],
            Some("Notes"),
            Some(&notes_home),
            FOREIGN,
        )
        .await;
        // The shelf's grant names no home and its directory entry names a
        // foreign service, which the agent could have written: its writer
        // mounts it at the configured service.
        approve(&agent, &remote, &shelf, &["get"], None, None, FOREIGN).await;

        let writers = NativeWriters {
            pending: Default::default(),
            remote: remote.clone(),
            open: Default::default(),
            mounts: Default::default(),
        };
        let key = SessionKey::derive("test");
        let tickets = crate::router::hosted::view::TicketKey::derive("test");
        let events = Events::default();
        let sink = events.sink();
        let endpoint = recording(&key, &tickets, &writers, &sink);
        let client = Client::connect(&endpoint, token(&agent, &remote).await).await;

        // The list is read from the agent space, names and all.
        let (spaces, error) = client.call("tonk_list_spaces", json!({})).await;
        assert!(!error, "{spaces}");
        let listed = spaces["spaces"].as_array().unwrap();
        assert_eq!(listed.len(), 3, "{spaces}");
        assert_eq!(listed[0]["subject"], json!(agent.did().to_string()));
        assert_eq!(listed[0]["home"], json!(true));
        let entry = |did: &Did| {
            listed
                .iter()
                .find(|entry| entry["subject"] == json!(did.to_string()))
                .unwrap()
                .clone()
        };
        assert_eq!(
            entry(&notes.did()),
            json!({ "subject": notes.did().to_string(), "access": "write", "name": "Notes" })
        );
        assert_eq!(
            entry(&shelf.did()),
            json!({ "subject": shelf.did().to_string(), "access": "read" })
        );

        // Read and write: the schema and a note land, as the agent.
        let subject = notes.did().to_string();
        for document in [SCHEMA.to_owned(), note("written")] {
            let (result, error) = client
                .call(
                    "tonk_evaluate",
                    json!({ "space": subject, "document": document }),
                )
                .await;
            assert!(!error, "evaluate: {result}");
        }
        // The write's own steps, as the writer timed them, reach the event.
        let written = events.last();
        assert_eq!(written.outcome, telemetry::Outcome::Ok);
        for step in ["writer.lock", "writer.pull", "writer.eval", "writer.push"] {
            assert!(written.step(step).is_some(), "{step}: {:?}", written.steps);
        }
        let (found, error) = client
            .call(
                "tonk_query",
                json!({ "space": subject, "document": find("written") }),
            )
            .await;
        assert!(!error, "query: {found}");
        assert!(found.to_string().contains("note written"), "{found}");

        // Read only: the shelf's note is seen, an evaluate is refused and
        // writes nothing.
        let shelved = shelf.did().to_string();
        let (found, error) = client
            .call(
                "tonk_query",
                json!({ "space": shelved, "document": find("shelved") }),
            )
            .await;
        assert!(!error, "query: {found}");
        assert!(found.to_string().contains("note shelved"), "{found}");
        let (refused, error) = client
            .call(
                "tonk_evaluate",
                json!({ "space": shelved, "document": note("refused") }),
            )
            .await;
        assert!(error, "a read grant evaluated: {refused}");
        assert!(refused.to_string().contains("only read"), "{refused}");
        let (after, error) = client
            .call(
                "tonk_query",
                json!({ "space": shelved, "document": find("refused") }),
            )
            .await;
        assert!(!error, "{after}");
        assert!(!after.to_string().contains("note refused"), "{after}");

        // Granted put while the shelf's writer is warm: the next evaluate
        // passes the front, and the writer pulls the new grant to land it.
        approve(&agent, &remote, &shelf, &["put"], None, None, FOREIGN).await;
        let (result, error) = client
            .call(
                "tonk_evaluate",
                json!({ "space": shelved, "document": note("granted") }),
            )
            .await;
        assert!(!error, "evaluate after the put grant: {result}");

        // A space the agent space holds no grant for.
        let elsewhere = Ed25519Signer::generate().await.unwrap().did().to_string();
        let (refused, error) = client
            .call(
                "tonk_query",
                json!({ "space": elsewhere, "document": find("written") }),
            )
            .await;
        assert!(error);
        assert!(refused.to_string().contains("has no access"), "{refused}");

        let mounts = writers.mounts.lock().await.clone();
        assert!(
            mounts.contains(&(notes.did(), notes_home.to_string())),
            "notes mounted at its grant's home: {mounts:?}"
        );
        assert!(
            mounts.contains(&(shelf.did(), remote.to_string())),
            "the shelf mounted at the configured service: {mounts:?}"
        );
        assert!(
            mounts.iter().all(|(_, mounted)| mounted != FOREIGN),
            "nothing mounted at the directory's address: {mounts:?}"
        );

        let open: Vec<Arc<SpaceWriter>> =
            writers.open.lock().await.drain().map(|(_, w)| w).collect();
        drop(open);
        service.stop().await.unwrap();
        other.stop().await.unwrap();
    }

    #[dialog_common::test]
    async fn chat_created_space_requires_confirmation_and_is_listed() {
        use crate::router::hosted::creation::{CONFIRM, CREATE};
        let service = AccessServiceAddress::start(Default::default())
            .await
            .unwrap();
        let remote: url::Url = service.address.ucan_endpoint().parse().unwrap();
        let agent = Ed25519Signer::generate().await.unwrap();
        let owner = Ed25519Signer::generate().await.unwrap();
        service
            .address
            .activate_customer(&owner, "owner@example.test")
            .await
            .unwrap();
        service
            .address
            .provision_subject(agent.did().as_ref())
            .await
            .unwrap();
        let grant = tonk_identity::created_space::permission(
            &owner,
            &agent.did(),
            &remote,
            dialog_ucan_core::time::Timestamp::five_minutes_from_now(),
        )
        .await
        .unwrap();
        let another_connection =
            issue_agent_session_with_grants(agent.clone(), &remote, std::slice::from_ref(&grant))
                .await
                .unwrap()
                .token;
        let bearer = issue_agent_session_with_grants(agent, &remote, &[grant])
            .await
            .unwrap()
            .token;
        let writers = NativeWriters {
            pending: Default::default(),
            remote,
            open: Default::default(),
            mounts: Default::default(),
        };
        let key = SessionKey::derive("test");
        let tickets = crate::router::hosted::view::TicketKey::derive("test");
        let endpoint = endpoint(&key, &tickets, &writers);
        let client = Client::connect(&endpoint, bearer.clone()).await;
        let card = Client::connect(&endpoint, bearer).await;
        let other = Client::connect(&endpoint, another_connection).await;
        let ask = client.result(CREATE, json!({"name":"Research"})).await;
        let buttons = &ask["structuredContent"]["card"]["answers"];
        let approve = buttons[1]["arguments"].clone();
        assert_eq!(
            other.result(CONFIRM, approve.clone()).await["isError"],
            true
        );
        assert_eq!(
            client
                .result(CONFIRM, buttons[0]["arguments"].clone())
                .await["isError"],
            false
        );
        assert_eq!(client.result(CONFIRM, approve).await["isError"], true);
        let list = client.result("tonk_list_spaces", json!({})).await;
        assert_eq!(
            list["structuredContent"]["spaces"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let ask = client.result(CREATE, json!({"name":"Research"})).await;
        let answer = &ask["structuredContent"]["card"]["answers"][1];
        assert_eq!(answer["tool"], CONFIRM);
        // The host may evict its warm writer while ChatGPT is showing the card.
        writers.open.lock().await.clear();
        let receipt = card.result(CONFIRM, answer["arguments"].clone()).await;
        let subject = receipt["structuredContent"]["space"]
            .as_str()
            .expect("creation receipt");
        let list = client.result("tonk_list_spaces", json!({})).await;
        assert!(
            list["structuredContent"]["spaces"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["subject"] == subject
                    && s["name"] == "Research"
                    && s["access"] == "write")
        );
        service.stop().await.unwrap();
    }

    /// A command that changes who has access to a space or what it is
    /// called is asked first, whatever the agent sends: `tonk_evaluate`
    /// holds it and answers an ask, and only the person's answer runs it.
    /// Leaving a space is the person's to confirm: `tonk_leave_space`
    /// answers an ask and changes nothing, and only the card's answer
    /// drops the grants the agent holds for it.
    #[dialog_common::test]
    async fn leaving_a_space_is_asked_first() {
        let service = AccessServiceAddress::start(Default::default())
            .await
            .unwrap();
        let agent = Ed25519Signer::import(&rand::random::<[u8; 32]>())
            .await
            .unwrap();
        let shelf = Ed25519Signer::generate().await.unwrap();
        for subject in [agent.did(), shelf.did()] {
            service
                .address
                .provision_subject(subject.as_ref())
                .await
                .unwrap();
        }
        let remote = url::Url::parse(&service.address.ucan_endpoint()).unwrap();
        approve(
            &agent,
            &remote,
            &shelf,
            // Read only: leaving needs no write access to the space left.
            &["get"],
            Some("Shelf"),
            None,
            FOREIGN,
        )
        .await;
        let writers = NativeWriters {
            pending: Default::default(),
            remote: remote.clone(),
            open: Default::default(),
            mounts: Default::default(),
        };
        let key = SessionKey::derive("test");
        let tickets = crate::router::hosted::view::TicketKey::derive("test");
        let endpoint = endpoint(&key, &tickets, &writers);
        let client = Client::connect(&endpoint, token(&agent, &remote).await).await;
        let shelf_did = shelf.did().to_string();
        let listed = || {
            let client = &client;
            let shelf_did = shelf_did.clone();
            async move {
                let (spaces, error) = client.call("tonk_list_spaces", json!({})).await;
                assert!(!error, "{spaces}");
                spaces["spaces"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["subject"] == json!(shelf_did))
            }
        };
        assert!(listed().await, "the shelf was not granted");

        // Asked: a card, and the agent still holds the space.
        let asked = client
            .result("tonk_leave_space", json!({ "space": shelf_did }))
            .await;
        assert_eq!(asked["isError"], false, "{asked}");
        let ask = &asked["structuredContent"]["card"];
        assert_eq!(ask["kind"], "ask", "{asked}");
        assert_eq!(ask["say"], "leave Shelf", "{ask}");
        assert!(listed().await, "asking left the space");

        // Its own space is not one it can leave.
        let (refused, error) = client
            .call(
                "tonk_leave_space",
                json!({ "space": agent.did().to_string() }),
            )
            .await;
        assert!(error, "{refused}");

        // Confirmed: the grants are dropped, and the receipt says so.
        let answers = ask["answers"].as_array().unwrap();
        assert_eq!(answers[1]["tool"], "tonk_proposal_apply", "{ask}");
        let left = client
            .result("tonk_proposal_apply", answers[1]["arguments"].clone())
            .await;
        assert_eq!(left["isError"], false, "{left}");
        let strip = &left["structuredContent"]["card"];
        assert_eq!(strip["kind"], "strip", "{left}");
        assert_eq!(strip["say"], "left Shelf", "{strip}");
        assert!(!listed().await, "the space is still listed after leaving");

        // Once only.
        let again = client
            .result("tonk_proposal_apply", answers[1]["arguments"].clone())
            .await;
        assert_eq!(again["isError"], true, "{again}");

        service.stop().await.unwrap();
    }

    #[dialog_common::test]
    async fn a_key_command_is_asked_first_even_without_confirm() {
        let service = AccessServiceAddress::start(Default::default())
            .await
            .unwrap();
        let agent = Ed25519Signer::import(&rand::random::<[u8; 32]>())
            .await
            .unwrap();
        service
            .address
            .provision_subject(agent.did().as_ref())
            .await
            .unwrap();
        let remote = url::Url::parse(&service.address.ucan_endpoint()).unwrap();
        let writers = NativeWriters {
            pending: Default::default(),
            remote: remote.clone(),
            open: Default::default(),
            mounts: Default::default(),
        };
        let key = SessionKey::derive("test");
        let tickets = crate::router::hosted::view::TicketKey::derive("test");
        let endpoint = endpoint(&key, &tickets, &writers);
        let bearer = token(&agent, &remote).await;
        let client = Client::connect(&endpoint, bearer).await;
        let space = agent.did().to_string();
        // The part of the core library a rename needs, as every space is
        // seeded with it.
        let seeded = client
            .result(
                "tonk_evaluate",
                json!({ "space": space, "document": RENAME_SCHEMA }),
            )
            .await;
        assert_eq!(seeded["isError"], false, "{seeded}");
        let run: u64 = rand::random();
        let name = format!("Renamed {run}");
        let rename = format!("tonk/rename-repository!:\n  subject: {space}\n  name: \"{name}\"\n");
        let renamed = || {
            let find = format!("tonk/repository:\n  this: {space}\n  name: ?name\n");
            let client = &client;
            let space = space.clone();
            let name = name.clone();
            async move {
                let (found, error) = client
                    .call("tonk_query", json!({ "space": space, "document": find }))
                    .await;
                assert!(!error, "{found}");
                found.to_string().contains(&name)
            }
        };

        // Sent as a plain write: held and asked, and nothing renamed.
        let asked = client
            .result(
                "tonk_evaluate",
                json!({ "space": space, "document": rename }),
            )
            .await;
        assert_eq!(asked["isError"], false, "{asked}");
        let ask = &asked["structuredContent"]["card"];
        assert_eq!(ask["kind"], "ask", "{asked}");
        let say = ask["say"].as_str().unwrap();
        assert!(say.starts_with("rename "), "{say}");
        assert!(say.contains(&name), "{say}");
        assert!(
            !renamed().await,
            "the rename ran before the person answered"
        );

        // Applied: the rename runs once.
        let answers = ask["answers"].as_array().unwrap();
        assert_eq!(answers[1]["tool"], "tonk_proposal_apply", "{ask}");
        let applied = client
            .result("tonk_proposal_apply", answers[1]["arguments"].clone())
            .await;
        assert_eq!(applied["isError"], false, "{applied}");
        assert_eq!(applied["structuredContent"]["card"]["kind"], "strip");
        assert!(renamed().await, "the confirmed rename did not run");

        // With another write beside it, it is refused: the person confirms
        // the command alone.
        let mixed =
            format!("{rename}mcp-note!:\n  this: urn:mcp:{run}:beside\n  title: \"beside\"\n");
        let (refused, error) = client
            .call(
                "tonk_evaluate",
                json!({ "space": space, "document": SCHEMA.to_owned() + &mixed }),
            )
            .await;
        assert!(error, "{refused}");
        assert!(refused.to_string().contains("on its own"), "{refused}");

        // Spelled so the source does not name it: the worker still finds
        // the command, nothing runs, and the person is asked.
        let other = format!("Escaped {run}");
        let escaped = format!(
            "\"tonk/rename-repository\\u0021\":\n  subject: {space}\n  name: \"{other}\"\n"
        );
        let asked = client
            .result(
                "tonk_evaluate",
                json!({ "space": space, "document": escaped }),
            )
            .await;
        assert_eq!(asked["isError"], false, "{asked}");
        assert_eq!(asked["structuredContent"]["card"]["kind"], "ask", "{asked}");
        let (found, _) = client
            .call(
                "tonk_query",
                json!({ "space": space, "document": format!("tonk/repository:\n  this: {space}\n  name: ?name\n") }),
            )
            .await;
        assert!(
            !found.to_string().contains(&other),
            "an escaped rename ran unasked: {found}"
        );

        // A query beside it could bind its inputs to other values by the
        // time the person answers: refused, and nothing runs.
        let queried = format!("tonk/repository:\n  this: {space}\n  name: ?name\n{rename}");
        let (refused, error) = client
            .call(
                "tonk_evaluate",
                json!({ "space": space, "document": queried }),
            )
            .await;
        assert!(error, "{refused}");
        assert!(refused.to_string().contains("on its own"), "{refused}");

        service.stop().await.unwrap();
    }

    /// What `core.yaml` declares for `member/expel`.
    const EXPEL_SCHEMA: &str = "attribute!: &expel-member/member
  description: The DID of the member to remove.
  the: xyz.tonk.command.expel-member/member
  as: entity
  role: :object
command!: &member/expel
  description: Remove a member from this space.
  with:
    member: expel-member/member
";

    /// `tonk_rename_space` holds the space's own rename for the person:
    /// nothing is renamed until they apply it, and then it runs once. A
    /// name that looks like more notation stays one name.
    #[dialog_common::test]
    async fn rename_space_asks_first_and_renames_once_applied() {
        let service = AccessServiceAddress::start(Default::default())
            .await
            .unwrap();
        let agent = Ed25519Signer::import(&rand::random::<[u8; 32]>())
            .await
            .unwrap();
        service
            .address
            .provision_subject(agent.did().as_ref())
            .await
            .unwrap();
        let remote = url::Url::parse(&service.address.ucan_endpoint()).unwrap();
        let writers = NativeWriters {
            pending: Default::default(),
            remote: remote.clone(),
            open: Default::default(),
            mounts: Default::default(),
        };
        let key = SessionKey::derive("test");
        let tickets = crate::router::hosted::view::TicketKey::derive("test");
        let endpoint = endpoint(&key, &tickets, &writers);
        let bearer = token(&agent, &remote).await;
        let client = Client::connect(&endpoint, bearer).await;
        let space = agent.did().to_string();
        let seeded = client
            .result(
                "tonk_evaluate",
                json!({ "space": space, "document": RENAME_SCHEMA }),
            )
            .await;
        assert_eq!(seeded["isError"], false, "{seeded}");
        let run: u64 = rand::random();
        let name = format!("Plans \"{run}\"\n  name: other");
        let find = format!("tonk/repository:\n  this: {space}\n  name: ?name\n");
        let current = || {
            let client = &client;
            let space = space.clone();
            let find = find.clone();
            async move {
                let (found, error) = client
                    .call("tonk_query", json!({ "space": space, "document": find }))
                    .await;
                assert!(!error, "{found}");
                found
            }
        };

        let asked = client
            .result("tonk_rename_space", json!({ "space": space, "name": name }))
            .await;
        assert_eq!(asked["isError"], false, "{asked}");
        let ask = &asked["structuredContent"]["card"];
        assert_eq!(ask["kind"], "ask", "{asked}");
        assert!(ask["say"].as_str().unwrap().starts_with("rename "), "{ask}");
        assert!(
            !current().await.to_string().contains(&run.to_string()),
            "the rename ran before the person answered"
        );

        let answers = ask["answers"].as_array().unwrap();
        assert_eq!(answers[1]["tool"], "tonk_proposal_apply", "{ask}");
        let applied = client
            .result("tonk_proposal_apply", answers[1]["arguments"].clone())
            .await;
        assert_eq!(applied["isError"], false, "{applied}");
        let found = current().await;
        assert!(
            found.to_string().contains(&run.to_string()),
            "the confirmed rename did not run: {found}"
        );

        // Blank and oversized names are refused before anything is held.
        for bad in [
            String::from("  "),
            "x".repeat(crate::router::hosted::propose::NAME_LIMIT + 1),
        ] {
            let (refused, error) = client
                .call("tonk_rename_space", json!({ "space": space, "name": bad }))
                .await;
            assert!(error, "{refused}");
        }

        service.stop().await.unwrap();
    }

    /// `tonk_remove_member` holds the space's own `member/expel` for the
    /// person: the card asks to remove that member, and a declined
    /// removal is dropped without running.
    #[dialog_common::test]
    async fn remove_member_asks_first_and_runs_nothing_when_declined() {
        let service = AccessServiceAddress::start(Default::default())
            .await
            .unwrap();
        let agent = Ed25519Signer::import(&rand::random::<[u8; 32]>())
            .await
            .unwrap();
        service
            .address
            .provision_subject(agent.did().as_ref())
            .await
            .unwrap();
        let remote = url::Url::parse(&service.address.ucan_endpoint()).unwrap();
        let writers = NativeWriters {
            pending: Default::default(),
            remote: remote.clone(),
            open: Default::default(),
            mounts: Default::default(),
        };
        let key = SessionKey::derive("test");
        let tickets = crate::router::hosted::view::TicketKey::derive("test");
        let endpoint = endpoint(&key, &tickets, &writers);
        let bearer = token(&agent, &remote).await;
        let client = Client::connect(&endpoint, bearer).await;
        let space = agent.did().to_string();
        let seeded = client
            .result(
                "tonk_evaluate",
                json!({ "space": space, "document": EXPEL_SCHEMA }),
            )
            .await;
        assert_eq!(seeded["isError"], false, "{seeded}");
        let member = Ed25519Signer::generate().await.unwrap().did().to_string();

        let asked = client
            .result(
                "tonk_remove_member",
                json!({ "space": space, "member": member }),
            )
            .await;
        assert_eq!(asked["isError"], false, "{asked}");
        let ask = &asked["structuredContent"]["card"];
        assert_eq!(ask["kind"], "ask", "{asked}");
        assert!(ask["say"].as_str().unwrap().starts_with("remove "), "{ask}");
        let answers = ask["answers"].as_array().unwrap();
        assert_eq!(answers[0]["tool"], "tonk_proposal_dismiss", "{ask}");
        let dismissed = client
            .result("tonk_proposal_dismiss", answers[0]["arguments"].clone())
            .await;
        assert_eq!(dismissed["isError"], false, "{dismissed}");
        // Dropped: the card's apply no longer finds it.
        let late = client
            .result("tonk_proposal_apply", answers[1]["arguments"].clone())
            .await;
        assert_eq!(late["isError"], true, "{late}");

        // Only a DID names a member.
        let (refused, error) = client
            .call(
                "tonk_remove_member",
                json!({ "space": space, "member": "sam\n  member: did:key:zOther" }),
            )
            .await;
        assert!(error, "{refused}");

        service.stop().await.unwrap();
    }

    #[dialog_common::test]
    async fn a_proposal_is_applied_once_and_only_in_its_own_session() {
        let service = AccessServiceAddress::start(Default::default())
            .await
            .unwrap();
        let agent = Ed25519Signer::import(&rand::random::<[u8; 32]>())
            .await
            .unwrap();
        service
            .address
            .provision_subject(agent.did().as_ref())
            .await
            .unwrap();
        let remote = url::Url::parse(&service.address.ucan_endpoint()).unwrap();
        let writers = NativeWriters {
            pending: Default::default(),
            remote: remote.clone(),
            open: Default::default(),
            mounts: Default::default(),
        };
        let key = SessionKey::derive("test");
        let tickets = crate::router::hosted::view::TicketKey::derive("test");
        let endpoint = endpoint(&key, &tickets, &writers);
        let bearer = token(&agent, &remote).await;
        let client = Client::connect(&endpoint, bearer.clone()).await;
        // Another MCP session of the same connection: another writer.
        let other = Client::connect(&endpoint, bearer).await;
        let space = agent.did().to_string();
        let run: u64 = rand::random();
        let note = |label: &str| {
            format!("mcp-note!:\n  this: urn:mcp:{run}:{label}\n  title: \"note {label}\"\n")
        };
        let holds = |label: &str| {
            let find = format!("mcp.note:\n  this: urn:mcp:{run}:{label}\n  title: ?title\n");
            let client = &client;
            let space = space.clone();
            let label = label.to_owned();
            async move {
                let (found, error) = client
                    .call("tonk_query", json!({ "space": space, "document": find }))
                    .await;
                assert!(!error, "{found}");
                found.to_string().contains(&format!("note {label}"))
            }
        };

        // A plain write is saved at once, and its card is the receipt.
        let wrote = client
            .result(
                "tonk_evaluate",
                json!({ "space": space, "document": SCHEMA }),
            )
            .await;
        assert_eq!(wrote["isError"], false, "{wrote}");
        let receipt = &wrote["structuredContent"]["card"];
        assert_eq!(receipt["kind"], "strip", "{wrote}");
        assert_eq!(receipt["byAgent"], true);
        assert_eq!(receipt["agent"]["did"], json!(space));

        // Proposed: an ask, and nothing written.
        let proposed = client
            .result(
                "tonk_evaluate",
                json!({ "space": space, "document": note("asked"), "confirm": true }),
            )
            .await;
        assert_eq!(proposed["isError"], false, "{proposed}");
        let ask = &proposed["structuredContent"]["card"];
        assert_eq!(ask["kind"], "ask", "{proposed}");
        assert_eq!(ask["role"], "write");
        assert_eq!(ask["changes"][0]["mark"], "+", "{ask}");
        assert_eq!(ask["changes"][0]["name"], "note asked");
        let answers = ask["answers"].as_array().unwrap();
        assert_eq!(answers[0]["tool"], "tonk_proposal_dismiss");
        assert_eq!(answers[1]["tool"], "tonk_proposal_apply");
        assert_eq!(answers[1]["kind"], "main");
        let arguments = answers[1]["arguments"].clone();
        assert!(
            proposed["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Nothing is written unless they apply it")
        );
        assert!(!holds("asked").await, "a proposal wrote");

        // Another session does not hold it, and leaves it held.
        let elsewhere = other.result("tonk_proposal_apply", arguments.clone()).await;
        assert_eq!(elsewhere["isError"], true, "{elsewhere}");
        assert_eq!(
            elsewhere["structuredContent"]["card"]["label"],
            "not applied"
        );
        assert!(!holds("asked").await, "another session applied it");

        // Applied once, by its own session.
        let applied = client
            .result("tonk_proposal_apply", arguments.clone())
            .await;
        assert_eq!(applied["isError"], false, "{applied}");
        let strip = &applied["structuredContent"]["card"];
        assert_eq!(strip["kind"], "strip", "{applied}");
        assert_eq!(strip["byAgent"], true);
        assert!(
            strip["say"]
                .as_str()
                .unwrap()
                .starts_with("added note asked to"),
            "{strip}"
        );
        assert!(holds("asked").await, "the applied note is missing");

        // Twice: refused, nothing more written.
        let again = client.result("tonk_proposal_apply", arguments).await;
        assert_eq!(again["isError"], true, "{again}");
        assert_eq!(again["structuredContent"]["card"]["kind"], "tell");

        // Dismissed: nothing written, and it cannot be applied after.
        let proposed = client
            .result(
                "tonk_evaluate",
                json!({ "space": space, "document": note("declined"), "confirm": true }),
            )
            .await;
        let arguments = proposed["structuredContent"]["card"]["answers"][1]["arguments"].clone();
        let dismissed = client
            .result("tonk_proposal_dismiss", arguments.clone())
            .await;
        assert_eq!(dismissed["isError"], false, "{dismissed}");
        assert_eq!(dismissed["structuredContent"]["card"]["kind"], "strip");
        let late = client.result("tonk_proposal_apply", arguments).await;
        assert_eq!(late["isError"], true, "{late}");
        assert!(!holds("declined").await, "a dismissed proposal wrote");

        // The space moves elsewhere after the preview: the change still does
        // what the person saw, so it is applied at the new head.
        let proposed = client
            .result(
                "tonk_evaluate",
                json!({ "space": space, "document": note("kept"), "confirm": true }),
            )
            .await;
        let arguments = proposed["structuredContent"]["card"]["answers"][0]["arguments"].clone();
        let (moved, error) = client
            .call(
                "tonk_evaluate",
                json!({ "space": space, "document": note("meanwhile") }),
            )
            .await;
        assert!(!error, "{moved}");
        let kept = client.result("tonk_proposal_apply", arguments).await;
        assert_eq!(kept["isError"], false, "{kept}");
        assert!(
            holds("kept").await,
            "a change unaffected by the move was refused"
        );

        // Someone changes the same item after the preview: the confirmed
        // change is not written over what the person never saw.
        let proposed = client
            .result(
                "tonk_evaluate",
                json!({ "space": space, "document": note("stale"), "confirm": true }),
            )
            .await;
        let arguments = proposed["structuredContent"]["card"]["answers"][0]["arguments"].clone();
        let theirs = format!("mcp-note!:\n  this: urn:mcp:{run}:stale\n  title: \"theirs\"\n");
        let (moved, error) = client
            .call(
                "tonk_evaluate",
                json!({ "space": space, "document": theirs }),
            )
            .await;
        assert!(!error, "{moved}");
        let stale = client.result("tonk_proposal_apply", arguments).await;
        assert_eq!(stale["isError"], true, "{stale}");
        let tell = &stale["structuredContent"]["card"];
        assert_eq!(tell["label"], "note stale changed", "{stale}");
        assert_eq!(
            tell["ledger"][0],
            json!({ "term": "theirs", "value": "theirs" })
        );
        assert_eq!(
            tell["ledger"][1],
            json!({ "term": "yours", "value": "note stale" })
        );
        assert!(!holds("stale").await, "a stale proposal wrote");
        // The same change, held again at the new head: use mine writes it.
        let answers = tell["answers"].as_array().unwrap();
        assert_eq!(answers[0]["label"], "use mine");
        assert_eq!(answers[1]["label"], "keep theirs");
        let mine = client
            .result("tonk_proposal_apply", answers[0]["arguments"].clone())
            .await;
        assert_eq!(mine["isError"], false, "{mine}");
        assert!(holds("stale").await, "use mine wrote nothing");

        // A document that writes nothing has nothing to confirm.
        let read = client
            .result(
                "tonk_evaluate",
                json!({
                    "space": space,
                    "document": format!("mcp.note:\n  this: urn:mcp:{run}:asked\n  title: ?t\n"),
                    "confirm": true,
                }),
            )
            .await;
        assert_eq!(read["isError"], false, "{read}");
        assert_eq!(read["structuredContent"]["card"]["kind"], "strip", "{read}");
        assert!(
            read["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("would change nothing")
        );
        // Nor has one that writes what is there already.
        let same = client
            .result(
                "tonk_evaluate",
                json!({ "space": space, "document": note("asked"), "confirm": true }),
            )
            .await;
        assert_eq!(same["isError"], false, "{same}");
        let strip = &same["structuredContent"]["card"];
        assert_eq!(strip["kind"], "strip", "{same}");
        assert!(
            strip["say"]
                .as_str()
                .unwrap()
                .starts_with("nothing changed in")
        );

        let open: Vec<Arc<SpaceWriter>> =
            writers.open.lock().await.drain().map(|(_, w)| w).collect();
        drop(open);
        service.stop().await.unwrap();
    }
}

/// Writers that answer the agent space's grants with `access`, and a
/// space's reads and writes with `answer`; each records the trace id the
/// request carried.
struct Scripted {
    agent: Did,
    access: AgentAccess,
    answer: fn() -> Response<Body>,
    traces: std::cell::RefCell<Vec<Option<String>>>,
}

impl Writers for Scripted {
    async fn call(
        &self,
        _verified: &Verified,
        _bearer: &str,
        _mcp_session: &str,
        space: &Did,
        request: Request<Body>,
    ) -> Response<Body> {
        self.traces
            .borrow_mut()
            .push(telemetry::trace_of(request.headers()));
        if request.uri().path() == ACCESS_ROUTE {
            assert_eq!(space, &self.agent);
            let mut response = rpc(StatusCode::OK, serde_json::to_value(&self.access).unwrap());
            response
                .headers_mut()
                .insert(SERVER_TIMING, HeaderValue::from_static("pull;dur=7"));
            return response;
        }
        (self.answer)()
    }
}

/// The agent's own space and `space`, granted read and write.
fn writable(agent: &Did, space: &Did) -> AgentAccess {
    let mut access = own(agent);
    access.spaces.insert(
        space.to_string(),
        SpaceAccess {
            read: true,
            write: true,
            grants: vec!["bafy-write".into()],
            ..SpaceAccess::default()
        },
    );
    access
}

#[dialog_common::test]
async fn a_tool_call_answers_its_trace_and_the_time_of_each_step() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let writers = Scripted {
        agent: agent.did(),
        access: own(&agent.did()),
        answer: || panic!("no space was named"),
        traces: Default::default(),
    };
    let events = Events::default();
    let sink = events.sink();
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let endpoint = recording(&key, &tickets, &writers, &sink);
    let bearer = token(&agent, &home()).await;
    let session = connect(&endpoint, &bearer).await;

    let response = endpoint
        .serve(tool_request(
            &bearer,
            &session,
            "tonk_list_spaces",
            json!({}),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let trace = response.headers()[TRACE_HEADER]
        .to_str()
        .unwrap()
        .to_owned();
    let timing = response.headers()[SERVER_TIMING]
        .to_str()
        .unwrap()
        .to_owned();

    // The trace reached the writer, and comes back to the client.
    assert_eq!(*writers.traces.borrow(), vec![Some(trace.clone())]);
    for step in ["verify;", "access;", "access.pull;dur=7", "total;"] {
        assert!(timing.contains(step), "{step} missing from {timing}");
    }
    let event = events.only();
    assert_eq!(event.trace, trace);
    assert_eq!(event.tool, "tonk_list_spaces");
    assert_eq!(event.outcome, telemetry::Outcome::Ok);
    assert_eq!(event.kind, None);
    assert_eq!(event.agent, telemetry::short_did(&agent.did()));
    assert_eq!(event.step("access.pull"), Some(7.0));
    assert!(event.ms >= 0.0);
}

#[dialog_common::test]
async fn a_refusal_is_recorded_with_its_reason_and_space() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let space = Ed25519Signer::generate().await.unwrap();
    let mut access = own(&agent.did());
    access.spaces.insert(
        space.did().to_string(),
        SpaceAccess {
            read: true,
            grants: vec!["bafy-read".into()],
            ..SpaceAccess::default()
        },
    );
    let writers = Scripted {
        agent: agent.did(),
        access,
        answer: || panic!("a refused call reached a writer"),
        traces: Default::default(),
    };
    let events = Events::default();
    let sink = events.sink();
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let endpoint = recording(&key, &tickets, &writers, &sink);
    let bearer = token(&agent, &home()).await;
    let session = connect(&endpoint, &bearer).await;

    let (_, error) = call_tool(
        &endpoint,
        &bearer,
        &session,
        "tonk_evaluate",
        json!({ "space": space.did().to_string(), "document": "x!: {}" }),
    )
    .await;
    assert!(error);
    let event = events.only();
    assert_eq!(event.outcome, telemetry::Outcome::Refused);
    assert_eq!(event.kind.as_deref(), Some("read_only"));
    assert_eq!(event.space, Some(telemetry::short_did(&space.did())));
}

#[dialog_common::test]
async fn a_malformed_call_is_invalid_not_a_failure() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let events = Events::default();
    let sink = events.sink();
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let endpoint = recording(&key, &tickets, &Unreachable, &sink);
    let bearer = token(&agent, &home()).await;
    let session = connect(&endpoint, &bearer).await;

    let (_, error) = call_tool(
        &endpoint,
        &bearer,
        &session,
        "tonk_query",
        json!({ "document": "x: {}" }),
    )
    .await;
    assert!(error);
    let event = events.only();
    assert_eq!(event.outcome, telemetry::Outcome::Invalid);
    assert_eq!(event.kind.as_deref(), Some("no_space"));

    // A name this endpoint could not serve is not written as given.
    call_tool(&endpoint, &bearer, &session, "Not A Tool!", json!({})).await;
    assert_eq!(events.last().tool, "other");
}

#[dialog_common::test]
async fn a_writer_failure_is_recorded_with_its_code_and_steps() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let space = Ed25519Signer::generate().await.unwrap();
    let writers = Scripted {
        agent: agent.did(),
        access: writable(&agent.did(), &space.did()),
        answer: || {
            let mut response = rpc(
                StatusCode::BAD_GATEWAY,
                json!({ "error": "push: 503", "code": "WRITE_NOT_LANDED" }),
            );
            response.headers_mut().insert(
                SERVER_TIMING,
                HeaderValue::from_static("lock;dur=1, pull;dur=20, eval;dur=3, push;dur=40"),
            );
            response
        },
        traces: Default::default(),
    };
    let events = Events::default();
    let sink = events.sink();
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let endpoint = recording(&key, &tickets, &writers, &sink);
    let bearer = token(&agent, &home()).await;
    let session = connect(&endpoint, &bearer).await;

    let response = endpoint
        .serve(tool_request(
            &bearer,
            &session,
            "tonk_evaluate",
            json!({ "space": space.did().to_string(), "document": "x!: {}" }),
        ))
        .await;
    let timing = response.headers()[SERVER_TIMING]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(timing.contains("writer.push;dur=40.0"), "{timing}");
    let trace = response.headers()[TRACE_HEADER]
        .to_str()
        .unwrap()
        .to_owned();
    // The access read and the write carried the same trace.
    assert_eq!(
        *writers.traces.borrow(),
        vec![Some(trace.clone()), Some(trace)]
    );

    let event = events.only();
    assert_eq!(event.outcome, telemetry::Outcome::Error);
    assert_eq!(event.kind.as_deref(), Some("write_not_landed"));
    assert_eq!(event.step("writer.pull"), Some(20.0));
    assert_eq!(event.step("writer.push"), Some(40.0));
    assert!(event.step("writer").is_some(), "{:?}", event.steps);
}

#[dialog_common::test]
fn a_rejected_request_is_invalid_and_a_refused_one_refused() {
    assert_eq!(
        writer_outcome(StatusCode::BAD_REQUEST),
        telemetry::Outcome::Invalid
    );
    assert_eq!(
        writer_outcome(StatusCode::FORBIDDEN),
        telemetry::Outcome::Refused
    );
    assert_eq!(
        writer_outcome(StatusCode::GATEWAY_TIMEOUT),
        telemetry::Outcome::Error
    );
}

/// Writers whose every answer is a revoked refusal, as the writers answer
/// once the session's grant is revoked.
struct Revoked;

impl Writers for Revoked {
    async fn call(
        &self,
        _verified: &Verified,
        _bearer: &str,
        _mcp_session: &str,
        _space: &Did,
        _request: Request<Body>,
    ) -> Response<Body> {
        rpc(
            StatusCode::FORBIDDEN,
            json!({ "error": "pull: 403: revoked", "code": "CREDENTIAL_REVOKED" }),
        )
    }
}

#[dialog_common::test]
async fn a_revoked_grant_is_recorded_as_a_refusal_not_a_failure() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let space = Ed25519Signer::generate().await.unwrap();
    let events = Events::default();
    let sink = events.sink();
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let bearer = token(&agent, &home()).await;

    // The session's own space: the agent space's writer refuses the read
    // of its grants.
    let endpoint = recording(&key, &tickets, &Revoked, &sink);
    let session = connect(&endpoint, &bearer).await;
    let (_, error) = call_tool(&endpoint, &bearer, &session, "tonk_list_spaces", json!({})).await;
    assert!(error);
    let event = events.last();
    assert_eq!(event.outcome, telemetry::Outcome::Refused);
    assert_eq!(event.kind.as_deref(), Some("credential_revoked"));

    // A granted space: the front still lists the grant, and the space's
    // writer is refused at its pull.
    let writers = Scripted {
        agent: agent.did(),
        access: writable(&agent.did(), &space.did()),
        answer: || {
            rpc(
                StatusCode::FORBIDDEN,
                json!({ "error": "pull: 403: revoked", "code": "CREDENTIAL_REVOKED" }),
            )
        },
        traces: Default::default(),
    };
    let endpoint = recording(&key, &tickets, &writers, &sink);
    let session = connect(&endpoint, &bearer).await;
    let (_, error) = call_tool(
        &endpoint,
        &bearer,
        &session,
        "tonk_evaluate",
        json!({ "space": space.did().to_string(), "document": "x!: {}" }),
    )
    .await;
    assert!(error);
    let event = events.last();
    assert_eq!(event.outcome, telemetry::Outcome::Refused);
    assert_eq!(event.kind.as_deref(), Some("credential_revoked"));
}

/// Subscriptions kept in memory, refusing with `refuse` when set.
#[derive(Default)]
struct Kept {
    subscribed: std::cell::RefCell<Vec<(super::super::events::Subscription, String, String)>>,
    stopped: std::cell::RefCell<Vec<String>>,
    refuse: Option<&'static str>,
}

#[async_trait::async_trait(?Send)]
impl super::super::events::Subscriptions for Kept {
    async fn subscribe(
        &self,
        subscription: &super::super::events::Subscription,
        bearer: &str,
        session: &str,
    ) -> Result<(), super::super::events::Refusal> {
        if let Some(reason) = self.refuse {
            return Err(super::super::events::Refusal {
                reason: reason.into(),
                message: "the callback did not echo the challenge".into(),
            });
        }
        self.subscribed
            .borrow_mut()
            .push((subscription.clone(), bearer.into(), session.into()));
        Ok(())
    }

    async fn unsubscribe(&self, id: &str) -> Result<(), String> {
        self.stopped.borrow_mut().push(id.into());
        Ok(())
    }
}

/// An `events/*` request.
fn event_request(bearer: &str, session: &str, method: &str, params: Value) -> Request<Body> {
    rpc_request(
        Some(bearer),
        Some(session),
        json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params }),
    )
}

fn mention_subscription(space: &Did) -> Value {
    json!({
        "name": "mention.created",
        "arguments": { "space": space.to_string(), "handle": "@chatgpt" },
        "delivery": {
            "mode": "webhook",
            "url": "https://chatgpt.example/mcp-events/cb_1",
            "secret": "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw",
        },
    })
}

#[dialog_common::test]
async fn events_are_offered_only_where_the_host_keeps_subscriptions() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let writers = Granting {
        agent: agent.did(),
        access: own(&agent.did()),
    };
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let bearer = token(&agent, &home()).await;

    let plain = endpoint(&key, &tickets, &writers);
    let (_, init) = answer(
        plain
            .serve(rpc_request(Some(&bearer), None, initialize()))
            .await,
    )
    .await;
    assert!(init["result"]["capabilities"].get("events").is_none());
    let session = connect(&plain, &bearer).await;
    let (_, listed) = answer(
        plain
            .serve(event_request(&bearer, &session, "events/list", json!({})))
            .await,
    )
    .await;
    assert_eq!(listed["error"]["code"], -32601);

    let kept = Kept::default();
    let mut publishing = endpoint(&key, &tickets, &writers);
    publishing.subscriptions = Some(&kept);
    let (_, init) = answer(
        publishing
            .serve(rpc_request(Some(&bearer), None, initialize()))
            .await,
    )
    .await;
    assert_eq!(init["result"]["capabilities"]["events"], json!({}));
    let (_, listed) = answer(
        publishing
            .serve(event_request(&bearer, &session, "events/list", json!({})))
            .await,
    )
    .await;
    assert_eq!(listed["result"]["events"][0]["name"], "mention.created");
    assert_eq!(
        listed["result"]["events"][0]["delivery"],
        json!(["webhook"])
    );
}

#[dialog_common::test]
async fn a_subscription_watches_a_readable_space_as_the_connection() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let space = Ed25519Signer::generate().await.unwrap();
    let unreadable = Ed25519Signer::generate().await.unwrap();
    let writers = Granting {
        agent: agent.did(),
        access: writable(&agent.did(), &space.did()),
    };
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let kept = Kept::default();
    let mut endpoint = endpoint(&key, &tickets, &writers);
    endpoint.subscriptions = Some(&kept);
    let bearer = token(&agent, &home()).await;
    let session = connect(&endpoint, &bearer).await;

    let subscribe = || {
        endpoint.serve(event_request(
            &bearer,
            &session,
            "events/subscribe",
            mention_subscription(&space.did()),
        ))
    };
    let (_, first) = answer(subscribe().await).await;
    let result = &first["result"];
    let id = result["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("sub_"), "{first}");
    assert_eq!(result["cursor"], Value::Null);
    assert_eq!(result["truncated"], false);
    let expires = result["refreshBefore"].as_str().unwrap();
    assert!(expires.ends_with('Z') && expires.len() == 20, "{expires}");
    {
        let subscribed = kept.subscribed.borrow();
        let (subscription, as_bearer, as_session) = &subscribed[0];
        assert_eq!(subscription.id, id);
        assert_eq!(subscription.handle, "chatgpt");
        assert_eq!(subscription.space, space.did().to_string());
        assert_eq!(subscription.origin, ORIGIN);
        assert_eq!(subscription.url, "https://chatgpt.example/mcp-events/cb_1");
        assert_eq!(as_bearer, &bearer);
        assert_eq!(as_session, &session);
    }
    // Asking again is a refresh of the same subscription.
    let (_, again) = answer(subscribe().await).await;
    assert_eq!(again["result"]["id"], json!(id));

    // A space the connection cannot read is refused before it is kept.
    let (_, refused) = answer(
        endpoint
            .serve(event_request(
                &bearer,
                &session,
                "events/subscribe",
                mention_subscription(&unreadable.did()),
            ))
            .await,
    )
    .await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    assert_eq!(kept.subscribed.borrow().len(), 2);

    let mut delivery = mention_subscription(&space.did());
    delivery["delivery"]
        .as_object_mut()
        .unwrap()
        .remove("secret");
    let (_, stopped) = answer(
        endpoint
            .serve(event_request(
                &bearer,
                &session,
                "events/unsubscribe",
                delivery,
            ))
            .await,
    )
    .await;
    assert_eq!(stopped["result"], json!({}));
    assert_eq!(*kept.stopped.borrow(), vec![id]);
}

#[dialog_common::test]
async fn a_callback_that_fails_verification_is_a_callback_endpoint_error() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let writers = Granting {
        agent: agent.did(),
        access: own(&agent.did()),
    };
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let kept = Kept {
        refuse: Some("challenge_failed"),
        ..Kept::default()
    };
    let mut endpoint = endpoint(&key, &tickets, &writers);
    endpoint.subscriptions = Some(&kept);
    let bearer = token(&agent, &home()).await;
    let session = connect(&endpoint, &bearer).await;
    // The agent's own space needs no grant.
    let (_, refused) = answer(
        endpoint
            .serve(event_request(
                &bearer,
                &session,
                "events/subscribe",
                mention_subscription(&agent.did()),
            ))
            .await,
    )
    .await;
    assert_eq!(refused["error"]["code"], -32015, "{refused}");
    assert_eq!(refused["error"]["data"]["reason"], "challenge_failed");
}

fn memo_answer() -> Response<Body> {
    rpc(
        StatusCode::OK,
        json!({
            "revision_before": null,
            "revision_after": null,
            "matches_before": [],
            "matches_after": [{ "label": "memo/full", "results": [{
                "this": "note:q",
                "fields": {
                    "at": "2026-12-02T16:00:00Z", "author": "did:key:z6MkJack",
                    "body": "@chatgpt what does this passage claim?", "mention": "id:chatgpt",
                    "on": "did:key:z6MkDoc", "quote": "sync is instant",
                },
            }] }],
            "commits": { "claims": 0, "entities": {} },
        }),
    )
}

fn failing_writer() -> Response<Body> {
    rpc(
        StatusCode::INTERNAL_SERVER_ERROR,
        json!({ "error": "pull failed", "code": "PULL_FAILED" }),
    )
}

#[dialog_common::test]
async fn a_poll_reads_mentions_and_tells_a_lost_grant_from_a_failure() {
    let agent = Ed25519Signer::generate().await.unwrap();
    let space = Ed25519Signer::generate().await.unwrap();
    let key = SessionKey::derive("test");
    let tickets = crate::router::hosted::view::TicketKey::derive("test");
    let bearer = token(&agent, &home()).await;
    let subscription = |space: &Did| super::super::events::Subscription {
        id: "sub_1".into(),
        space: space.to_string(),
        handle: "chatgpt".into(),
        url: "https://chatgpt.example/cb".into(),
        secret: "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw".into(),
        expires_ms: u64::MAX,
        origin: ORIGIN.into(),
    };

    let writers = Scripted {
        agent: agent.did(),
        access: writable(&agent.did(), &space.did()),
        answer: memo_answer,
        traces: Default::default(),
    };
    let reading = endpoint(&key, &tickets, &writers);
    let events = reading
        .poll(&subscription(&space.did()), &bearer, "session")
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, "note:q");
    assert_eq!(events[0].1["data"]["quote"], "sync is instant");

    // The grant is gone: stop.
    let revoked = Scripted {
        agent: agent.did(),
        access: own(&agent.did()),
        answer: || panic!("a refused poll reached the space"),
        traces: Default::default(),
    };
    let endpoint_revoked = endpoint(&key, &tickets, &revoked);
    assert!(matches!(
        endpoint_revoked
            .poll(&subscription(&space.did()), &bearer, "session")
            .await,
        Err(PollError::Refused(_))
    ));
    // A bad token can never read again: stop.
    assert!(matches!(
        endpoint_revoked
            .poll(&subscription(&space.did()), "not a token", "session")
            .await,
        Err(PollError::Refused(_))
    ));

    // The writer failed: try again later.
    let failing = Scripted {
        agent: agent.did(),
        access: writable(&agent.did(), &space.did()),
        answer: failing_writer,
        traces: Default::default(),
    };
    let endpoint_failing = endpoint(&key, &tickets, &failing);
    assert!(matches!(
        endpoint_failing
            .poll(&subscription(&space.did()), &bearer, "session")
            .await,
        Err(PollError::Failed(_))
    ));
}
