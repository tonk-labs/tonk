use super::*;
use std::collections::BTreeSet;

fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

struct Passage {
    page: String,
    title: String,
    block: String,
    comment: Option<String>,
    text: String,
    matched: BTreeSet<String>,
}

impl App {
    pub async fn search_passages(&self, root: &str, queries: &[String]) -> Result<Json> {
        if !(1..=4).contains(&queries.len()) || queries.iter().any(|q| q.chars().count() > 256) {
            bail!("Supply one to four queries of up to 256 characters each");
        }
        let terms: Vec<_> = queries.iter().map(|q| words(q)).collect();
        if terms.iter().any(BTreeSet::is_empty) {
            bail!("Each query needs at least one word");
        }
        let wanted: BTreeSet<_> = terms.iter().flatten().cloned().collect();
        let mut frequency = HashMap::<String, usize>::new();
        let mut passages = Vec::new();

        for field in [TEXT, COMMENT_TEXT] {
            for (id, value) in self.store.scan(field).await? {
                let Value::String(raw) = value else { continue };
                let text = if field == TEXT { plain(&raw) } else { raw };
                let matched: BTreeSet<_> = words(&text).intersection(&wanted).cloned().collect();
                if matched.is_empty() {
                    continue;
                }
                let mut block = id.clone();
                let mut comment = None;
                if field == COMMENT_TEXT {
                    let attrs = self.store.attrs(&id).await?;
                    let Some(target) = eref(&attrs, COMMENT_TARGET) else {
                        continue;
                    };
                    block = target;
                    comment = Some(id);
                }
                let chain = self.ancestry(&block).await?;
                let is_page =
                    |a: &Attrs| matches!(s(a, TYPE).as_deref(), Some("page" | "database"));
                if chain.first().and_then(|(_, a)| parent_of(a)).as_deref() != Some(WORKSPACE)
                    || chain.iter().any(|(_, a)| b(a, TRASHED))
                    || !chain.iter().any(|(id, a)| id == root && is_page(a))
                {
                    continue;
                }
                let Some((page, attrs)) = chain.iter().rev().find(|(_, a)| is_page(a)) else {
                    continue;
                };
                if page == &block && comment.is_none() {
                    continue;
                }
                for term in &matched {
                    *frequency.entry(term.clone()).or_default() += 1;
                }
                passages.push(Passage {
                    page: page.clone(),
                    title: plain(&s(attrs, TEXT).unwrap_or_default()),
                    block,
                    comment,
                    text,
                    matched,
                });
            }
        }

        let mut groups = Vec::new();
        for (query, terms) in queries.iter().zip(terms) {
            let mut hits = Vec::new();
            for p in &passages {
                let mut score = 0.0;
                let mut rarest = None;
                for term in terms.intersection(&p.matched) {
                    let count = frequency[term];
                    score += (1.0 + passages.len() as f64 / count as f64).ln();
                    if rarest.is_none_or(|(_, n)| count < n) {
                        rarest = Some((term, count));
                    }
                }
                if let Some((term, _)) = rarest {
                    hits.push((score, p, term));
                }
            }
            hits.sort_by(|a, b| {
                b.0.total_cmp(&a.0)
                    .then(a.1.block.cmp(&b.1.block))
                    .then(a.1.comment.cmp(&b.1.comment))
            });
            let results: Vec<_> = hits.into_iter().take(4).map(|(_, p, term)| {
                let excerpt = if p.text.chars().count() <= 320 { p.text.clone() } else { snippet(&p.text, term) };
                json!({"page":p.page,"title":p.title,"block":p.block,"comment":p.comment,"excerpt":excerpt})
            }).collect();
            groups.push(json!({"query":query,"results":results}));
        }
        Ok(json!(groups))
    }
}
