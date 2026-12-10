//! Credentials: the team code, invite codes and member tokens.
//!
//! The team code lets anyone who has it sign in as a person of their
//! choosing; an invite code signs in one person, once.
//!
//! A member token is 32 random bytes, given out once: to a person as a
//! cookie when they open their invite link, to an agent as the bearer token
//! in its MCP configuration. The server keeps only hashes, in
//! `credentials.json` beside the repository, never in the workspace, where
//! every member's tools could read them.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

/// How long an invite link can be opened.
const INVITE_TTL_MS: i128 = 7 * 24 * 60 * 60 * 1000;

#[derive(Default, Serialize, Deserialize)]
struct Credentials {
    /// Token hash to member id.
    tokens: BTreeMap<String, String>,
    /// Invite code hash to the invite.
    invites: BTreeMap<String, Invite>,
}

#[derive(Serialize, Deserialize)]
struct Invite {
    member: String,
    expires: i128,
}

pub struct Auth {
    path: PathBuf,
    state: Mutex<Credentials>,
    /// The hash of the team code, which signs in any person by name however
    /// often it is used. Kept in memory only.
    team: std::sync::OnceLock<String>,
}

pub fn secret() -> String {
    let bytes: [u8; 32] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash(secret: &str) -> String {
    dialog_common::Blake3Hash::hash(secret.as_bytes())
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Auth {
    pub fn open(dir: &str) -> Result<Self> {
        let path = PathBuf::from(dir).join("credentials.json");
        let state = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(_) => Credentials::default(),
        };
        Ok(Self {
            path,
            state: Mutex::new(state),
            team: std::sync::OnceLock::new(),
        })
    }

    /// Let `code` sign in anyone, by name, until this server stops.
    pub fn set_team_code(&self, code: &str) -> Result<()> {
        self.team
            .set(hash(code))
            .map_err(|_| anyhow::anyhow!("a team code is already set"))
    }

    /// Whether `code` is the team code.
    pub fn is_team_code(&self, code: &str) -> bool {
        self.team.get().is_some_and(|team| *team == hash(code))
    }

    fn save(&self, state: &Credentials) -> Result<()> {
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(state)?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// A new token for `member`. Returned once; only its hash is kept.
    pub async fn issue_token(&self, member: &str) -> Result<String> {
        let token = secret();
        let mut state = self.state.lock().await;
        state.tokens.insert(hash(&token), member.to_string());
        self.save(&state)?;
        Ok(token)
    }

    /// A one-time invite code for `member`.
    pub async fn issue_invite(&self, member: &str) -> Result<String> {
        let code = secret();
        let mut state = self.state.lock().await;
        state.invites.insert(
            hash(&code),
            Invite {
                member: member.to_string(),
                expires: crate::model::now_ms() + INVITE_TTL_MS,
            },
        );
        self.save(&state)?;
        Ok(code)
    }

    /// Spend an invite code: the member it was for, if it was live.
    pub async fn redeem(&self, code: &str) -> Result<Option<String>> {
        let mut state = self.state.lock().await;
        let Some(invite) = state.invites.remove(&hash(code)) else {
            return Ok(None);
        };
        let now = crate::model::now_ms();
        state.invites.retain(|_, i| i.expires > now);
        self.save(&state)?;
        Ok((invite.expires > now).then_some(invite.member))
    }

    /// The member a token belongs to.
    pub async fn member_for(&self, token: &str) -> Option<String> {
        self.state.lock().await.tokens.get(&hash(token)).cloned()
    }

    /// Forget one token (signing out).
    pub async fn revoke_token(&self, token: &str) -> Result<()> {
        let mut state = self.state.lock().await;
        state.tokens.remove(&hash(token));
        self.save(&state)
    }

    /// Forget every token and invite of `member`.
    pub async fn revoke_member(&self, member: &str) -> Result<()> {
        let mut state = self.state.lock().await;
        state.tokens.retain(|_, m| m != member);
        state.invites.retain(|_, i| i.member != member);
        self.save(&state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth() -> Auth {
        let dir = std::env::temp_dir().join(format!("nd-auth-{}", crate::model::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        Auth::open(dir.to_str().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn it_spends_an_invite_once() {
        let auth = auth();
        let code = auth.issue_invite("m1").await.unwrap();
        assert_eq!(auth.redeem(&code).await.unwrap().as_deref(), Some("m1"));
        assert_eq!(auth.redeem(&code).await.unwrap(), None);
    }

    #[tokio::test]
    async fn it_recognises_the_team_code_without_saving_it() {
        let auth = auth();
        auth.set_team_code("team-code").unwrap();
        assert!(auth.is_team_code("team-code"));
        assert!(!auth.is_team_code("other"));
        assert_eq!(auth.redeem("team-code").await.unwrap(), None);
        auth.issue_token("m1").await.unwrap();
        let saved = std::fs::read_to_string(&auth.path).unwrap();
        assert!(!saved.contains(&hash("team-code")));
        let reopened = Auth::open(auth.path.parent().unwrap().to_str().unwrap()).unwrap();
        assert!(!reopened.is_team_code("team-code"));
    }

    #[tokio::test]
    async fn it_keeps_only_hashes_and_survives_a_restart() {
        let auth = auth();
        let token = auth.issue_token("m1").await.unwrap();
        let saved = std::fs::read_to_string(&auth.path).unwrap();
        assert!(!saved.contains(&token));
        let reopened = Auth::open(auth.path.parent().unwrap().to_str().unwrap()).unwrap();
        assert_eq!(reopened.member_for(&token).await.as_deref(), Some("m1"));
    }

    #[tokio::test]
    async fn it_revokes_every_credential_of_a_member() {
        let auth = auth();
        let token = auth.issue_token("m1").await.unwrap();
        let code = auth.issue_invite("m1").await.unwrap();
        let other = auth.issue_token("m2").await.unwrap();
        auth.revoke_member("m1").await.unwrap();
        assert_eq!(auth.member_for(&token).await, None);
        assert_eq!(auth.redeem(&code).await.unwrap(), None);
        assert_eq!(auth.member_for(&other).await.as_deref(), Some("m2"));
    }
}
