//! Account-free MCP. A host holds an opaque OAuth credential per connection.
//! Its per-call conversation identifier selects a chat only within that connection.

use axum::body::{Body, to_bytes};
use futures_util::lock::Mutex;
use http::{Response, StatusCode, header};
use serde_json::{Value, json};
use tonk_worker::{agent_join, mcp::SessionKey};
use worker::{DurableObject, Env, Fetch, Request, RequestInit, State, durable_object};

const JOIN: &str = "tonk_join_space";
const LEAVE: &str = "tonk_leave_space";
const QUERY: &str = "tonk_query";
const EDIT: &str = "tonk_evaluate";

fn tools() -> Vec<Value> {
    let mut join = agent_join::tools().remove(0);
    join["description"] = json!(
        "Join this chat to the space using the passlink the person supplied. Show the receipt."
    );
    let tool = |name: &str, description: &str, writes: bool, document: bool| {
        let mut properties = json!({"space": {"type": "string", "description":"The space DID on this chat's join receipt."}});
        let mut required = vec!["space"];
        if document {
            properties["document"] = json!({"type":"string","minLength":1});
            required.push("document");
        }
        json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
            "annotations":{"readOnlyHint":!writes,"destructiveHint":writes}})
    };
    let mut tools = vec![
        join,
        tool(
            QUERY,
            "Query a space joined in this chat using a Tonk document.",
            false,
            true,
        ),
        tool(
            EDIT,
            "Apply a Tonk document to a writable space joined in this chat.",
            true,
            true,
        ),
        tool(
            LEAVE,
            "Remove this chat's access to the space.",
            true,
            false,
        ),
    ];
    if let Some(leave) = tools.iter_mut().find(|tool| tool["name"] == LEAVE) {
        leave["_meta"] = json!({"ui":{"visibility":["model","app"]},"openai/widgetAccessible":true});
    }
    tools
}

fn result(value: Value) -> Value {
    json!({"isError":false,"structuredContent":value,"content":[{"type":"text","text":value.to_string()}]})
}

fn refused(reason: &str) -> Value {
    json!({"isError":true,"content":[{"type":"text","text":reason}]})
}

async fn active(origin: &str, token: &str) -> worker::Result<bool> {
    if !token.starts_with("guest.") || token.len() > 256 {
        return Ok(false);
    }
    let mut init = RequestInit::new();
    init.with_method(worker::Method::Post)
        .with_redirect(worker::RequestRedirect::Manual)
        .with_body(Some(token.into()));
    let request = Request::new_with_init(&format!("{origin}/oauth/guest/introspect"), &init)?;
    let mut response = Fetch::Request(request).send().await?;
    if response.status_code() != 200 {
        return Ok(false);
    }
    Ok(response.json::<Value>().await?["active"] == true)
}

pub async fn serve(
    request: http::Request<Body>,
    env: &Env,
    key: &SessionKey,
    origin: &str,
) -> worker::Result<Response<Body>> {
    let token = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .map(|(_, s)| s)
        .unwrap_or("");
    if !active(origin, token).await? {
        return Ok(Response::builder().status(401).header(header::WWW_AUTHENTICATE,
            format!("Bearer resource_metadata=\"{origin}/.well-known/oauth-protected-resource/mcp/guest\"")).body(Body::empty()).unwrap());
    }
    if request.method() != http::Method::POST {
        return Ok(super::json(
            StatusCode::METHOD_NOT_ALLOWED,
            json!({"error":"POST required"}),
        ));
    }
    let token = token.to_owned();
    let Ok(bytes) = to_bytes(request.into_body(), 256 * 1024).await else {
        return Ok(super::json(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"error":"request too large"}),
        ));
    };
    let Ok(msg) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(super::json(
            StatusCode::BAD_REQUEST,
            json!({"error":"invalid JSON"}),
        ));
    };
    let id = &msg["id"];
    let params = &msg["params"];
    let rpc_error = |code, message| {
        super::json(
            StatusCode::OK,
            json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}),
        )
    };
    if msg["jsonrpc"] != "2.0" || !msg["method"].is_string() {
        return Ok(rpc_error(-32600, "Invalid request"));
    }
    if id.is_null() {
        return Ok(Response::builder().status(202).body(Body::empty()).unwrap());
    }
    let answer = match msg["method"].as_str().unwrap_or_default() {
        "initialize" => {
            json!({"protocolVersion":"2025-06-18","serverInfo":{"name":"tonk-guest","version":env!("CARGO_PKG_VERSION")},"capabilities":{"tools":{},"resources":{},"extensions":{"io.modelcontextprotocol/ui":{}}}})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":tools()}),
        "resources/list" => json!({"resources":agent_join::resources()}),
        "resources/templates/list" => json!({"resourceTemplates":[]}),
        "resources/read" => match params["uri"]
            .as_str()
            .and_then(|uri| agent_join::read_resource(uri, origin))
        {
            Some(r) => r,
            None => return Ok(rpc_error(-32602, "Unknown resource")),
        },
        "tools/call" => {
            if !matches!(params["name"].as_str(), Some(JOIN | QUERY | EDIT | LEAVE)) {
                return Ok(rpc_error(-32602, "Unknown tool"));
            }
            if let Some(chat) = params["_meta"]["openai/session"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 512)
            {
                let object = env
                    .durable_object("GUEST_CHAT")?
                    .id_from_name(&key.guest_chat(&token, chat))?
                    .get_stub()?;
                let body = json!({"name":params["name"],"arguments":params["arguments"]});
                let mut init = RequestInit::new();
                init.with_method(worker::Method::Post)
                    .with_body(Some(body.to_string().into()));
                let mut response = object
                    .fetch_with_request(Request::new_with_init("https://chat.invalid/call", &init)?)
                    .await?;
                response.json::<Value>().await?
            } else {
                refused(
                    "ChatGPT did not identify this conversation. Open the passlink in your browser to use the space.",
                )
            }
        }
        _ => return Ok(rpc_error(-32601, "Unknown method")),
    };
    Ok(super::json(
        StatusCode::OK,
        json!({"jsonrpc":"2.0","id":id,"result":answer}),
    ))
}

#[durable_object]
pub struct GuestChat {
    state: State,
    remote: Option<url::Url>,
    calls: Mutex<()>,
}

impl DurableObject for GuestChat {
    fn new(state: State, env: Env) -> Self {
        Self {
            state,
            remote: super::remote(&env).and_then(|s| s.parse().ok()),
            calls: Mutex::new(()),
        }
    }
    async fn fetch(&self, mut request: Request) -> worker::Result<worker::Response> {
        let _lock = self.calls.lock().await;
        let msg: Value = request.json().await?;
        let args = &msg["arguments"];
        let Some(remote) = &self.remote else {
            return worker::Response::error("Guest service is unavailable", 503);
        };
        let storage = self.state.storage();
        let answer = if msg["name"] == JOIN {
            match agent_join::GuestGrant::from_link(
                args["link"].as_str().unwrap_or_default(),
                remote,
            )
            .await
            {
                Ok((grant, receipt)) => {
                    storage
                        .set_alarm(std::time::Duration::from_secs(24 * 60 * 60))
                        .await?;
                    storage
                        .put(receipt["space"].as_str().unwrap(), &grant)
                        .await?;
                    result(receipt)
                }
                Err(reason) => refused(&reason),
            }
        } else if let Some(space) = args["space"]
            .as_str()
            .filter(|s| s.parse::<dialog_varsig::Did>().is_ok())
        {
            if msg["name"] == LEAVE {
                storage.delete(space).await?;
                result(json!({"space":space,"left":true}))
            } else if let Some(grant) = storage.get::<agent_join::GuestGrant>(space).await? {
                match grant
                    .run(
                        msg["name"] == EDIT,
                        args["document"].as_str().unwrap_or_default(),
                    )
                    .await
                {
                    Ok(answer) => result(json!({"space":space,"answer":answer})),
                    Err(reason) => refused(&reason),
                }
            } else {
                refused("This chat has no access to that space.")
            }
        } else {
            refused("Name the space from this chat's join receipt.")
        };
        worker::Response::from_json(&answer)
    }
    async fn alarm(&self) -> worker::Result<worker::Response> {
        let _lock = self.calls.lock().await;
        self.state.storage().delete_all().await?;
        worker::Response::empty()
    }
}
