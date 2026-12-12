//! A view identifies a space. Lending still needs its owner's passkey.
use super::{B64, SessionKey, tool_result};
use base64::Engine as _;
use dialog_varsig::Did;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(super) const TOOL: &str = "tonk_request_view_access";

pub(super) fn tool() -> Value {
    json!({
        "name": TOOL,
        "title": "Ask for access to a Tonk space",
        "description": "Ask the person to lend this connected agent access to the space containing a Tonk view. Show the matching code and approval URL. Access begins only after they approve in Tonk.",
        "annotations": { "readOnlyHint": true, "destructiveHint": false, "openWorldHint": false },
        "inputSchema": {
            "type": "object",
            "properties": {
                "url": { "type": "string" },
                "access": { "type": "string", "enum": ["read", "write"] }
            },
            "required": ["url", "access"],
            "additionalProperties": false
        }
    })
}

#[derive(Deserialize, Serialize)]
struct Request {
    agent: Did,
    space: Did,
    access: String,
    nonce: String,
    expires: i64,
}

impl SessionKey {
    fn lending_mac(&self, origin: &str, payload: &str) -> blake3::Hash {
        let mut mac = blake3::Hasher::new_keyed(&self.0);
        mac.update(b"tonk-view-lending-v1\0");
        mac.update(origin.as_bytes());
        mac.update(&[0]);
        mac.update(payload.as_bytes());
        mac.finalize()
    }

    pub(super) fn request_view(&self, agent: &Did, origin: &str, args: &Value, now: i64) -> Value {
        let Some((space, access)) = (|| {
            let url = url::Url::parse(args["url"].as_str()?).ok()?;
            if url.origin().ascii_serialization() != origin
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return None;
            }
            let mut parts = url.path_segments()?;
            if parts.next()? != "space" {
                return None;
            }
            let key = parts.next()?.replace("%3A", ":").replace("%3a", ":");
            let space = key.parse::<Did>().ok()?;
            let access = args["access"].as_str()?;
            matches!(access, "read" | "write").then_some((space, access))
        })() else {
            return tool_result(
                json!("Use a view URL from this Tonk and choose read or write."),
                true,
            );
        };
        let request = Request {
            agent: agent.clone(),
            space,
            access: access.into(),
            expires: now + 600,
            nonce: hex::encode(rand::random::<[u8; 16]>()),
        };
        let payload = B64.encode(serde_json::to_vec(&request).expect("serializable request"));
        let mac = self.lending_mac(origin, &payload);
        let handle = format!("lend.{payload}.{}", B64.encode(mac.as_bytes()));
        tool_result(
            json!({"code":code(&request.nonce),"open_tonk":format!("{origin}/settings/agent?request={handle}"),"message":"Compare the code in Tonk and approve with your passkey."}),
            false,
        )
    }

    /// Read an authentic, unexpired request. The host also records consumption.
    pub fn describe_lending(&self, origin: &str, handle: &str, now: i64) -> Option<Value> {
        if handle.len() > 2048 {
            return None;
        }
        let (payload, tag) = handle.strip_prefix("lend.")?.split_once('.')?;
        let tag: [u8; 32] = B64.decode(tag).ok()?.try_into().ok()?;
        if self.lending_mac(origin, payload) != blake3::Hash::from_bytes(tag) {
            return None;
        }
        let request: Request = serde_json::from_slice(&B64.decode(payload).ok()?).ok()?;
        (request.expires > now).then(|| json!({"agent":request.agent,"space":request.space,"access":request.access,"code":code(&request.nonce),"expires":request.expires,"id":request.nonce}))
    }
}

fn code(nonce: &str) -> String {
    format!("{}-{}", &nonce[..3], &nonce[3..6]).to_ascii_uppercase()
}
