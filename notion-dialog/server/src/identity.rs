//! The `/auth/*` routes: claiming an invite with a new passkey, signing a
//! device in, and managing members, devices, agents and invites. Every
//! grant they record is a delegation the browser signed (see `access`);
//! these handlers only check who is asking and keep the workspace's member
//! entities in step.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value as Json, json};

use crate::access::{Kind as GrantKind, Level, Session, decode};
use crate::model::members::{Kind, Member};
use crate::{Ctx, json_response, same_origin};

pub const COOKIE: &str = "nd_session";
/// The prefix of an agent's bearer token; the rest is its key's seed.
pub const AGENT_TOKEN: &str = "nd_agent_";

/// Who a request comes from: a browser session (cookie) or an agent
/// (bearer token).
pub struct Caller {
    pub session: Session,
    pub member: Member,
    token: String,
}

fn cookie_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|pair| {
            pair.trim()
                .strip_prefix(COOKIE)
                .and_then(|rest| rest.strip_prefix('='))
                .map(str::to_string)
        })
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|v| v.trim().to_string())
}

/// The caller, if the request carries a live session or agent key whose
/// member is still in the workspace.
pub async fn caller(ctx: &Ctx, headers: &HeaderMap) -> Option<Caller> {
    let (session, token) = if let Some(token) = bearer(headers) {
        let seed = token.strip_prefix(AGENT_TOKEN)?;
        (ctx.access.agent(seed).await?, token)
    } else {
        let token = cookie_token(headers)?;
        (ctx.access.session(&token).await?, token)
    };
    let member = ctx.app.member(&session.member).await.ok()??;
    Some(Caller {
        session,
        member,
        token,
    })
}

pub fn unauthorized() -> Response {
    json_response(
        StatusCode::UNAUTHORIZED,
        json!({ "error": "sign in with your passkey, or open an invite link from an admin of this workspace" }),
    )
}

fn forbidden(message: &str) -> Response {
    json_response(StatusCode::FORBIDDEN, json!({ "error": message }))
}

fn bad(e: anyhow::Error) -> Response {
    json_response(
        StatusCode::BAD_REQUEST,
        json!({ "error": format!("{e:#}") }),
    )
}

fn cross_origin() -> Response {
    forbidden("cross-origin request refused")
}

/// A person signed in from a browser of this site.
async fn person(ctx: &Ctx, headers: &HeaderMap) -> Result<Caller, Box<Response>> {
    if !same_origin(ctx, headers) {
        return Err(Box::new(cross_origin()));
    }
    match caller(ctx, headers).await {
        Some(c) if !c.session.agent && c.member.kind == Kind::Person => Ok(c),
        Some(_) => Err(Box::new(forbidden("only people manage members"))),
        None => Err(Box::new(unauthorized())),
    }
}

fn body_json(body: &Bytes) -> Json {
    serde_json::from_slice(body).unwrap_or_else(|_| json!({}))
}

fn arg<'a>(body: &'a Json, key: &str) -> &'a str {
    body.get(key).and_then(Json::as_str).unwrap_or("").trim()
}

fn set_cookie(ctx: &Ctx, value: &str, max_age: u64) -> String {
    let secure = if ctx.public.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}")
}

fn member_json(m: &Member, level: Option<Level>) -> Json {
    json!({
        "id": m.id,
        "name": m.name,
        "kind": m.kind.as_str(),
        "level": level.map(Level::as_str),
    })
}

fn signed_in(ctx: &Ctx, token: &str, member: &Member, session: &Session) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json".to_string()),
            (header::SET_COOKIE, set_cookie(ctx, token, 12 * 60 * 60)),
        ],
        json!({
            "member": member_json(member, Some(session.level)),
            "account": session.account,
            "device": session.principal,
        })
        .to_string(),
    )
        .into_response()
}

/// Run `f` as `member` writing from the web, so the workspace's history
/// names them.
async fn as_member<T>(
    member: &str,
    f: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    crate::model::ORIGIN
        .scope(
            "web".into(),
            crate::store::AUTHOR.scope(member.to_string(), f),
        )
        .await
}

/// Who is signed in, and the workspace a browser signs delegations for.
pub async fn me(State(ctx): State<Ctx>, headers: HeaderMap) -> Response {
    let workspace = ctx.access.workspace();
    match caller(&ctx, &headers).await {
        Some(c) => json_response(
            StatusCode::OK,
            json!({
                "member": member_json(&c.member, Some(c.session.level)),
                "account": c.session.account,
                "device": c.session.principal,
                "workspace": workspace,
                "owner": ctx.access.owner().await,
            }),
        ),
        None => json_response(
            StatusCode::UNAUTHORIZED,
            json!({
                "error": "signed out",
                "workspace": workspace,
                "claimed": ctx.access.owner().await.is_some(),
            }),
        ),
    }
}

pub async fn challenge(State(ctx): State<Ctx>, headers: HeaderMap) -> Response {
    if !same_origin(&ctx, &headers) {
        return cross_origin();
    }
    json_response(
        StatusCode::OK,
        json!({ "nonce": ctx.access.challenge().await, "workspace": ctx.access.workspace() }),
    )
}

/// Claim an invite with a new account: its passkey's wrapped secret, the
/// invite key's delegation to the account, and the account's delegation
/// to this browser's device key, which signs in.
pub async fn claim(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    if !same_origin(&ctx, &headers) {
        return cross_origin();
    }
    let body = body_json(&body);
    let result = async {
        let claim = decode(arg(&body, "claim"))?;
        let plan = ctx.access.plan_claim(arg(&body, "invite"), &claim).await?;
        if let Some((member, _)) = ctx.access.account(&plan.account()).await
            && plan.attach.as_deref() != Some(member.as_str())
        {
            anyhow::bail!("this passkey's account is already a member; sign in instead");
        }
        ctx.access
            .put_custody(
                arg(&body, "custody"),
                arg(&body, "envelope"),
                arg(&body, "custody_nonce"),
                arg(&body, "custody_signature"),
            )
            .await?;
        let member =
            match &plan.attach {
                Some(id) => ctx.app.member(id).await?.ok_or_else(|| {
                    anyhow::anyhow!("the member this link was for has been removed")
                })?,
                None => {
                    let name = match arg(&body, "name") {
                        "" => plan.name.clone(),
                        name => name.to_string(),
                    };
                    ctx.app.add_member(&name, Kind::Person, None).await?
                }
            };
        ctx.access.complete_claim(&plan, &member.id).await?;
        let (token, session) = ctx
            .access
            .sign_in(
                arg(&body, "device"),
                Some(arg(&body, "delegation")),
                Some(arg(&body, "label").chars().take(120).collect()),
                arg(&body, "nonce"),
                arg(&body, "signature"),
            )
            .await?;
        ctx.app.notify("members");
        Ok::<_, anyhow::Error>((token, member, session))
    }
    .await;
    match result {
        Ok((token, member, session)) => signed_in(&ctx, &token, &member, &session),
        Err(e) => bad(e),
    }
}

/// The wrapped account secret for the holder of a passkey's custody key.
pub async fn unlock(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    if !same_origin(&ctx, &headers) {
        return cross_origin();
    }
    let body = body_json(&body);
    match ctx
        .access
        .unlock(
            arg(&body, "custody"),
            arg(&body, "nonce"),
            arg(&body, "signature"),
        )
        .await
    {
        Ok(envelope) => json_response(StatusCode::OK, json!({ "envelope": envelope })),
        Err(e) => bad(e),
    }
}

/// Sign a device in: its signature over a challenge, and the first time,
/// its account's delegation to it.
pub async fn session(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    if !same_origin(&ctx, &headers) {
        return cross_origin();
    }
    let body = body_json(&body);
    let delegation = Some(arg(&body, "delegation")).filter(|d| !d.is_empty());
    let label = Some(arg(&body, "label").chars().take(120).collect::<String>());
    let result = async {
        let (token, session) = ctx
            .access
            .sign_in(
                arg(&body, "device"),
                delegation,
                label,
                arg(&body, "nonce"),
                arg(&body, "signature"),
            )
            .await?;
        let member = ctx
            .app
            .member(&session.member)
            .await?
            .ok_or_else(|| anyhow::anyhow!("this member has been removed"))?;
        Ok::<_, anyhow::Error>((token, member, session))
    }
    .await;
    match result {
        Ok((token, member, session)) => signed_in(&ctx, &token, &member, &session),
        Err(e) => json_response(
            StatusCode::UNAUTHORIZED,
            json!({ "error": format!("{e:#}") }),
        ),
    }
}

/// Sign out: end the session and revoke this device's delegation, so its
/// key can never sign in again.
pub async fn signout(State(ctx): State<Ctx>, headers: HeaderMap) -> Response {
    if let Some(c) = caller(&ctx, &headers).await
        && !c.session.agent
    {
        if let Some(device) = device_grant(&ctx, &c.session).await {
            let _ = ctx.access.revoke(&c.session, &device).await;
        }
        ctx.access.end_session(&c.token).await;
    }
    (
        StatusCode::OK,
        [(header::SET_COOKIE, set_cookie(&ctx, "", 0))],
        "",
    )
        .into_response()
}

/// The grant of the device a session signs in with.
async fn device_grant(ctx: &Ctx, session: &Session) -> Option<String> {
    let roster = ctx.access.roster().await;
    roster["grants"]
        .as_array()?
        .iter()
        .find(|g| {
            g["kind"] == "device"
                && g["audience"] == session.principal.as_str()
                && g["revoked"].is_null()
        })
        .and_then(|g| g["cid"].as_str().map(str::to_string))
}

/// Members with their levels, and every grant: the members page.
pub async fn roster(State(ctx): State<Ctx>, headers: HeaderMap) -> Response {
    let Some(c) = caller(&ctx, &headers).await else {
        return unauthorized();
    };
    let result = async {
        let mut members = ctx.app.list_members().await?;
        let levels = ctx.access.levels().await;
        if let Some(list) = members["members"].as_array_mut() {
            for m in list {
                let id = m["id"].as_str().unwrap_or_default().to_string();
                m["level"] = json!(levels.get(&id).map(|l| l.as_str()));
            }
        }
        let mut roster = ctx.access.roster().await;
        roster["members"] = members["members"].take();
        roster["me"] = json!({
            "member": c.member.id,
            "level": c.session.level.as_str(),
            "account": c.session.account,
            "device": c.session.principal,
        });
        Ok::<_, anyhow::Error>(roster)
    }
    .await;
    match result {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => bad(e),
    }
}

/// Record an invite this device signed: the link itself is made in the
/// browser, from a secret the server never sees.
pub async fn invite(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    let c = match person(&ctx, &headers).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    let body = body_json(&body);
    let result = async {
        let delegation = decode(arg(&body, "delegation"))?;
        let attach = match arg(&body, "member") {
            "" => None,
            id => {
                let m = ctx
                    .app
                    .member(id)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("no such member"))?;
                anyhow::ensure!(m.kind == Kind::Person, "agents sign in with their own key");
                Some(m.id)
            }
        };
        let name = arg(&body, "name");
        anyhow::ensure!(
            attach.is_some() || !name.is_empty(),
            "an invite needs the person's name"
        );
        let (cid, level) = ctx
            .access
            .add_invite(&c.session, &delegation, name, attach)
            .await?;
        ctx.app.notify("members");
        Ok::<_, anyhow::Error>(json!({ "cid": cid, "level": level.as_str() }))
    }
    .await;
    match result {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => bad(e),
    }
}

/// Connect an agent: the person's account delegated to the agent's key
/// in the browser, which keeps the key for the agent's configuration.
pub async fn agent(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    let c = match person(&ctx, &headers).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    let body = body_json(&body);
    let result = async {
        let delegation = decode(arg(&body, "delegation"))?;
        let name = arg(&body, "name");
        anyhow::ensure!(!name.is_empty(), "an agent needs a name");
        let member = as_member(&c.member.id, async {
            ctx.app
                .add_member(name, Kind::Agent, Some(&c.member.id))
                .await
        })
        .await?;
        match ctx
            .access
            .add_agent(&c.session, &delegation, name, &member.id)
            .await
        {
            Ok((cid, level)) => Ok(json!({
                "member": member_json(&member, Some(level)),
                "cid": cid,
                "url": format!("{}/mcp", ctx.public),
            })),
            Err(e) => {
                let _ = as_member(&c.member.id, ctx.app.remove_member(&member.id)).await;
                Err(e)
            }
        }
    }
    .await;
    match result {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => bad(e),
    }
}

/// Revoke one grant: a device, an agent's key or an unused invite.
pub async fn revoke(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    let c = match person(&ctx, &headers).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    let body = body_json(&body);
    let cid = arg(&body, "cid").to_string();
    let result = async {
        let kind = ctx.access.revoke(&c.session, &cid).await?;
        if kind == GrantKind::Agent {
            // An agent holds one key; with it revoked it is gone.
            let roster = ctx.access.roster().await;
            let agent = roster["grants"]
                .as_array()
                .and_then(|gs| gs.iter().find(|g| g["cid"] == cid.as_str()))
                .and_then(|g| g["member"].as_str().map(str::to_string));
            if let Some(agent) = agent {
                as_member(&c.member.id, ctx.app.remove_member(&agent)).await?;
            }
        }
        ctx.app.notify("members");
        Ok::<_, anyhow::Error>(json!({ "revoked": cid }))
    }
    .await;
    match result {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => bad(e),
    }
}

/// Remove a member: revoke their memberships, and with them their devices
/// and agents. What they wrote stays.
pub async fn remove(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    let c = match person(&ctx, &headers).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    let body = body_json(&body);
    let id = arg(&body, "member").to_string();
    if id == c.member.id {
        return bad(anyhow::anyhow!("you cannot remove yourself"));
    }
    let result = async {
        let agents = ctx.access.remove_member(&c.session, &id).await?;
        as_member(&c.member.id, async {
            if ctx.app.member(&id).await?.is_some() {
                ctx.app.remove_member(&id).await?;
            }
            for agent in agents {
                if ctx.app.member(&agent).await?.is_some() {
                    ctx.app.remove_member(&agent).await?;
                }
            }
            Ok(())
        })
        .await?;
        ctx.app.notify("members");
        Ok::<_, anyhow::Error>(json!({ "removed": id }))
    }
    .await;
    match result {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => bad(e),
    }
}

/// Add a passkey to the signed-in account: the same account secret,
/// wrapped by the new passkey's PRF.
pub async fn passkey(State(ctx): State<Ctx>, headers: HeaderMap, body: Bytes) -> Response {
    let c = match person(&ctx, &headers).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    let body = body_json(&body);
    let result = async {
        // The account's own signature over the custody key: only someone
        // holding the account secret can attach a passkey to it.
        crate::access::verify_signed(
            &c.session.account,
            arg(&body, "account_signature"),
            crate::access::CUSTODY_CONTEXT,
            &[
                &ctx.access.workspace(),
                arg(&body, "nonce"),
                arg(&body, "custody"),
            ],
        )?;
        ctx.access
            .put_custody(
                arg(&body, "custody"),
                arg(&body, "envelope"),
                arg(&body, "nonce"),
                arg(&body, "custody_signature"),
            )
            .await?;
        Ok::<_, anyhow::Error>(json!({ "ok": true }))
    }
    .await;
    match result {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => bad(e),
    }
}
