//! Members: the people and agents that change the workspace.
//!
//! A member is workspace data, so every member's tools can read who is who.
//! Credentials are not: they live with the server (see `auth`).

use anyhow::{Result, bail};
use serde_json::{Value as Json, json};

use super::{App, int, new_id, now_ms, s};
use crate::schema::*;
use dialog_corpus::Value;

use crate::store::{Change, entity};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Person,
    Agent,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Person => "person",
            Kind::Agent => "agent",
        }
    }
}

/// A member as the server checks it on each request.
#[derive(Clone, Debug)]
pub struct Member {
    pub id: String,
    pub name: String,
    pub kind: Kind,
}

impl App {
    /// Add a member. Its key is derived now and recorded, so history can be
    /// read back to it.
    pub async fn add_member(&self, name: &str, kind: Kind, owner: Option<&str>) -> Result<Member> {
        let name = name.trim();
        if name.is_empty() {
            bail!("a member needs a name");
        }
        if let Some(owner) = owner {
            match self.member(owner).await? {
                Some(m) if m.kind == Kind::Person => {}
                _ => bail!("an agent's owner must be a person in the workspace"),
            }
        }
        let id = new_id();
        let key = self.store.member_key(&id).await?;
        let e = entity(&id)?;
        let mut changes = vec![
            Change::Set(e.clone(), MEMBER_NAME.into(), Value::String(name.into())),
            Change::Set(
                e.clone(),
                MEMBER_KIND.into(),
                Value::String(kind.as_str().into()),
            ),
            Change::Set(e.clone(), MEMBER_KEY.into(), Value::String(key)),
            Change::Set(e.clone(), MEMBER_JOINED.into(), Value::SignedInt(now_ms())),
        ];
        if let Some(owner) = owner {
            changes.push(Change::Set(
                e,
                MEMBER_OWNER.into(),
                Value::Entity(entity(owner)?),
            ));
        }
        self.store.commit(changes).await?;
        self.notify("members");
        Ok(Member {
            id,
            name: name.into(),
            kind,
        })
    }

    /// A current (not removed) member.
    pub async fn member(&self, id: &str) -> Result<Option<Member>> {
        let attrs = self.store.attrs(id).await?;
        let Some(name) = s(&attrs, MEMBER_NAME) else {
            return Ok(None);
        };
        if attrs.contains_key(MEMBER_REMOVED) {
            return Ok(None);
        }
        let kind = match s(&attrs, MEMBER_KIND).as_deref() {
            Some("agent") => Kind::Agent,
            _ => Kind::Person,
        };
        Ok(Some(Member {
            id: id.into(),
            name,
            kind,
        }))
    }

    /// Revoke a member: it can no longer sign in. What it wrote stays.
    pub async fn remove_member(&self, id: &str) -> Result<()> {
        if self.member(id).await?.is_none() {
            bail!("no such member");
        }
        // An agent stays when the person who connected it is removed; it is
        // removed on its own.
        self.store
            .commit(vec![Change::Set(
                entity(id)?,
                MEMBER_REMOVED.into(),
                Value::SignedInt(now_ms()),
            )])
            .await?;
        self.notify("members");
        Ok(())
    }

    /// The current people, oldest first.
    pub async fn people(&self) -> Result<Vec<Member>> {
        let mut out = Vec::new();
        for (id, _) in self.store.scan(MEMBER_NAME).await? {
            if let Some(m) = self.member(&id).await?
                && m.kind == Kind::Person
            {
                let joined = int(&self.store.attrs(&id).await?, MEMBER_JOINED).unwrap_or(0);
                out.push((joined, m));
            }
        }
        out.sort_by_key(|(joined, _)| *joined);
        Ok(out.into_iter().map(|(_, m)| m).collect())
    }

    /// Every member, removed ones included, so old changes keep a name.
    pub async fn list_members(&self) -> Result<Json> {
        let mut out = Vec::new();
        for (id, _) in self.store.scan(MEMBER_NAME).await? {
            let attrs = self.store.attrs(&id).await?;
            let owner = match attrs.get(MEMBER_OWNER) {
                Some(Value::Entity(e)) => Some(crate::store::id_of(e)),
                _ => None,
            };
            let owner_name = match &owner {
                Some(o) => s(&self.store.attrs(o).await?, MEMBER_NAME),
                None => None,
            };
            out.push(json!({
                "id": id,
                "name": s(&attrs, MEMBER_NAME),
                "kind": s(&attrs, MEMBER_KIND).unwrap_or_else(|| "person".into()),
                "owner": owner,
                "owner_name": owner_name,
                "key": s(&attrs, MEMBER_KEY),
                "joined": int(&attrs, MEMBER_JOINED),
                "removed": int(&attrs, MEMBER_REMOVED),
            }));
        }
        out.sort_by_key(|m| m["joined"].as_i64().unwrap_or(0));
        Ok(json!({ "members": out }))
    }

    /// The member who writes with key `did`, by name and id.
    pub async fn member_by_key(&self, did: &str) -> Result<Option<(String, String)>> {
        let ids = self
            .store
            .having(MEMBER_KEY, Value::String(did.into()))
            .await?;
        let Some(id) = ids.into_iter().next() else {
            return Ok(None);
        };
        let name = s(&self.store.attrs(&id).await?, MEMBER_NAME).unwrap_or_default();
        Ok(Some((id, name)))
    }
}
