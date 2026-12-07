//! Follow decision-register edges from the evidence found by passage search.
use super::*;

struct Decision {
    row: String,
    page: String,
    block: String,
    scope: String,
    applicability: String,
    replaces: Vec<String>,
}

fn source_anchor(url: &str) -> Option<(&str, &str)> {
    let (path, block) = url.split_once('#')?;
    let slug = path.rsplit('/').next()?.split('?').next()?;
    let page = slug.rsplit('-').next()?;
    (valid_id(page) && valid_id(block)).then_some((page, block))
}

impl App {
    async fn succession_records(&self) -> Result<Vec<Decision>> {
        let mut records = Vec::new();
        for prop in self
            .store
            .having(PROP_NAME, Value::String("Supersedes".into()))
            .await?
        {
            let attrs = self.attrs(&prop).await?;
            let Some(db) = eref(&attrs, PROP_DATABASE) else {
                continue;
            };
            if s(&attrs, PROP_TYPE).as_deref() != Some("relation")
                || eref(&attrs, PROP_RELATION).as_ref() != Some(&db)
                || self.is_hidden(&db).await?
            {
                continue;
            }
            let props = self.properties(&db).await?;
            let field = |name: &str| props.iter().find(|p| p.name == name).map(|p| cell(&p.id));
            let Some(source) = field("Source passage") else {
                continue;
            };
            let scope = field("Scope");
            let applicability = field("Applicability");
            for (row, attrs) in self.live_children(&db).await? {
                let Some(url) = s(&attrs, &source) else {
                    continue;
                };
                let Some((page, block)) = source_anchor(&url) else {
                    continue;
                };
                if self.is_hidden(block).await?
                    || self.container(block).await?.as_deref() != Some(page)
                {
                    continue;
                }
                records.push(Decision {
                    row,
                    page: page.into(),
                    block: block.into(),
                    scope: scope
                        .as_ref()
                        .and_then(|key| s(&attrs, key))
                        .unwrap_or_default(),
                    applicability: applicability
                        .as_ref()
                        .and_then(|key| s(&attrs, key))
                        .unwrap_or_default(),
                    replaces: s(&attrs, &cell(&prop))
                        .and_then(|v| serde_json::from_str(&v).ok())
                        .unwrap_or_default(),
                });
            }
        }
        Ok(records)
    }

    // Only explicit copy attributions link an entire derivative page to its source.
    async fn copy_sources(&self, page: &str) -> Result<HashSet<String>> {
        let mut sources = HashSet::new();
        let mut pending = vec![page.to_string()];
        while let Some(id) = pending.pop() {
            if !sources.insert(id.clone()) {
                continue;
            }
            for (_, attrs) in self.live_children(&id).await? {
                if matches!(s(&attrs, TYPE).as_deref(), Some("page" | "database")) {
                    continue;
                }
                let text = s(&attrs, TEXT).unwrap_or_default();
                let lower = text.to_lowercase();
                for (pos, _) in lower.match_indices("from [") {
                    let prefix = &lower[..pos];
                    if !(prefix.ends_with("copied ")
                        || prefix.ends_with("adapted ")
                        || prefix.rsplit('.').next().unwrap_or("").contains("pasted "))
                    {
                        continue;
                    }
                    let Some((label, link)) = lower[pos + 6..].split_once("](page:") else {
                        continue;
                    };
                    if label.contains(']') {
                        continue;
                    }
                    let Some((target, _)) = link.split_once(')') else {
                        continue;
                    };
                    if valid_id(target)
                        && !sources.contains(target)
                        && !self.is_hidden(target).await?
                    {
                        pending.push(target.to_owned());
                    }
                }
            }
        }
        Ok(sources)
    }

    pub(super) async fn follow_supersedes(
        &self,
        draft: &str,
        page: &str,
        hits: &mut Vec<Json>,
    ) -> Result<()> {
        // An unqualified historical search keeps its original evidence ordering.
        let words: HashSet<_> = draft
            .split(|c: char| !c.is_alphanumeric())
            .map(str::to_lowercase)
            .collect();
        if hits.is_empty()
            || !["still", "current", "currently", "now", "today", "latest"]
                .iter()
                .any(|w| words.contains(*w))
        {
            return Ok(());
        }
        let records = self.succession_records().await?;
        if records.is_empty() {
            return Ok(());
        }
        let mut seen = HashSet::new();
        for hit in hits.iter_mut() {
            let owner = hit["id"].as_str().unwrap_or_default();
            let sources = self.copy_sources(owner).await?;
            for old in &records {
                let direct =
                    old.block == hit["block"].as_str().unwrap_or_default() || old.row == owner;
                // A page-level attribution is ambiguous if multiple decisions cite that page.
                let copied = old.page != owner
                    && sources.contains(&old.page)
                    && records.iter().filter(|r| r.page == old.page).count() == 1;
                if !direct && !copied {
                    continue;
                }
                let mut current = old;
                let mut visited = HashSet::new();
                loop {
                    if !visited.insert(&current.row) {
                        current = old;
                        break;
                    }
                    let mut successors =
                        records.iter().filter(|r| r.replaces.contains(&current.row));
                    let Some(next) = successors.next() else { break };
                    if successors.next().is_some() {
                        current = old;
                        break;
                    }
                    current = next;
                }
                if current.row == old.row || current.page == page {
                    continue;
                }
                let title = Self::summary(&current.page, &self.attrs(&current.page).await?);
                let old_title = s(&self.attrs(&old.page).await?, TEXT).unwrap_or_default();
                let mut reason = format!("Supersedes {old_title}");
                for detail in [&current.scope, &current.applicability] {
                    if !detail.is_empty() {
                        reason.push_str(" · ");
                        reason.push_str(detail);
                    }
                }

                let excerpt =
                    plain(&s(&self.attrs(&current.block).await?, TEXT).unwrap_or_default());
                *hit = json!({"id":current.page,"title":title["title"],"block":current.block,"reason":reason,"excerpt":excerpt});
                break;
            }
        }
        hits.retain(|hit| seen.insert(hit["block"].as_str().unwrap_or_default().to_owned()));
        Ok(())
    }
}
