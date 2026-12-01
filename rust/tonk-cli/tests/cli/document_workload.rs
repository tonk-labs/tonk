//! Native storage workload and randomized multi-replica convergence checks.
use crate::common::TestSite;
use anyhow::{Result, ensure};
use dialog_corpus::{Changes, Entity, Pick, Relation, Selector, Update, Value};
use futures_util::StreamExt;
use rand::{Rng, SeedableRng, rngs::StdRng, seq::SliceRandom};
use serde_json::json;
use std::{fs, path::Path, time::Instant};
use tonk_document::{Content, Document, Edit, Format, Stamp, engine::EditRequest, session};

const WRITERS: usize = 10;
const PHRASES: &[&str] = &[
    "reviewed ",
    "pending ",
    "confirmed ",
    "for the next review ",
    "after the trial ",
    "ready ",
    "revised ",
    "on Friday ",
];

fn number(name: &str, default: u64) -> Result<u64> {
    Ok(match std::env::var(name) {
        Ok(value) => value.parse()?,
        Err(std::env::VarError::NotPresent) => default,
        Err(error) => return Err(error.into()),
    })
}

// Choose word boundaries so multilingual edits never split a surrogate pair.
fn gesture(text: &str, rng: &mut StdRng) -> (Edit, String) {
    let mut starts: Vec<_> = text
        .char_indices()
        .filter_map(|(at, c)| c.is_whitespace().then_some(at + c.len_utf8()))
        .collect();
    starts.push(0);
    let at = starts[rng.random_range(0..starts.len())];
    let word_end = text[at..]
        .find(char::is_whitespace)
        .map_or(text.len(), |n| at + n);
    let kind = rng.random_range(0..10);
    let end = if kind < 5 { at } else { word_end };
    let mut insert = if kind < 8 {
        PHRASES[rng.random_range(0..PHRASES.len())]
    } else {
        ""
    };
    if text[at..end] == *insert {
        insert = "updated ";
    }
    let mut expected = text.to_owned();
    expected.replace_range(at..end, insert);
    (
        Edit::Splice {
            at: text[..at].encode_utf16().count(),
            delete: text[at..end].encode_utf16().count(),
            text: insert.into(),
        },
        expected,
    )
}

fn identity(day: usize, round: usize, writer: usize) -> (Stamp, EditRequest) {
    let time = 1_780_300_800 + ((day + 2 * (day / 5)) * 86400 + round * 60 + writer) as i64;
    (
        Stamp {
            author: Some(format!("writer-{writer:02}")),
            time,
        },
        EditRequest {
            id: format!("gesture-{day}-{round}-{writer}"),
            time,
        },
    )
}

fn prose(content: &Content) -> &str {
    match content {
        Content::Text(s) => s,
        Content::Table(_) => panic!("expected prose"),
    }
}

#[derive(Default)]
struct Footprint {
    bytes: u64,
    allocated: u64,
    files: u64,
}

fn footprint(dir: &Path, total: &mut Footprint) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let e = entry?;
        let m = e.metadata()?;
        if m.is_dir() {
            footprint(&e.path(), total)?;
        } else if m.is_file() {
            total.bytes += m.len();
            total.files += 1;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                total.allocated += 512 * m.blocks();
            }
        }
    }
    Ok(())
}

fn size(path: &Path) -> Result<Footprint> {
    let mut f = Footprint::default();
    footprint(path, &mut f)?;
    Ok(f)
}

fn quantile(us: &[u128], pct: usize) -> u128 {
    us.get((us.len() * pct).div_ceil(100).saturating_sub(1))
        .copied()
        .unwrap_or(0)
}

#[tokio::test]
#[ignore = "two-week on-disk performance workload"]
async fn two_week_notebook() -> Result<()> {
    let days = usize::try_from(number("TONK_BENCH_DAYS", 10)?)?;
    let rounds = usize::try_from(number("TONK_BENCH_ROUNDS", 20)?)?;
    let seed = number("TONK_BENCH_SEED", 731)?;
    ensure!(days > 0 && rounds > 0);
    let focus = u32::try_from(number("TONK_BENCH_FOCUS_PERCENT", 40)?)?;
    ensure!(focus <= 100, "focus percentage must be between 0 and 100");
    let mut rng = StdRng::seed_from_u64(seed);
    let fixture = TestSite::new().await?;
    let branch = fixture.site.branch().await?;
    let env = &fixture.site.operator;
    let root = &fixture.site.root;
    let baseline = size(root)?;
    let archive = root.join("main/archive");
    let archive_baseline = size(&archive)?;
    let mut blocks = Vec::new();
    for (i, para) in include_str!("../../../../DESIGN.md")
        .split("\n\n")
        .filter(|s| s.len() > 200 && s.len() < 1500)
        .take(12)
        .enumerate()
    {
        let entity: Entity = format!("id:design/paragraph/{i}").parse()?;
        let saved = session::write(
            branch.handle(),
            &entity,
            Some(Format::Text),
            None,
            &[Edit::SetText { text: para.into() }],
            &Stamp::default(),
            env,
        )
        .await?;
        blocks.push((entity, saved.snapshot, saved.size));
    }
    ensure!(
        blocks.len() >= 6,
        "design fixture needs several prose blocks"
    );
    // Replay these exact visible states on a separate site after timing Automerge.
    let entities: Vec<_> = blocks.iter().map(|(entity, _, _)| entity.clone()).collect();
    let seeds = blocks
        .iter()
        .enumerate()
        .map(|(i, (_, snapshot, _))| (i, prose(&snapshot.content).to_owned()))
        .collect();
    let mut trace = vec![seeds];
    let mut cell_written = 0usize;
    let mut inserted = 0usize;
    let mut deleted_units = 0usize;
    let mut stale = 0usize;
    for day in 0..=days {
        let mut times = vec![];
        let mut hot_times = vec![];
        let mut other_times = vec![];
        let day_start = Instant::now();
        if day > 0 {
            let mut writes = Vec::new();
            for round in 0..rounds {
                // Ten open editors observe a snapshot before any of their saves land.
                let observed: Vec<_> = blocks.iter().map(|(_, s, _)| s.clone()).collect();
                let mut order: Vec<_> = (0..WRITERS).collect();
                order.shuffle(&mut rng);
                for writer in order {
                    let i = if rng.random_ratio(focus, 100) {
                        0
                    } else {
                        rng.random_range(0..blocks.len())
                    };
                    let (entity, latest, stored) = &mut blocks[i];
                    let base = &observed[i];
                    stale += usize::from(latest.heads != base.heads);
                    let (edit, _) = gesture(prose(&base.content), &mut rng);
                    if let Edit::Splice { text, delete, .. } = &edit {
                        inserted += text.len();
                        deleted_units += delete;
                    }
                    let (stamp, request) = identity(day - 1, round, writer);
                    let start = Instant::now();
                    let saved = session::write_request(
                        branch.handle(),
                        entity,
                        None,
                        &base.heads,
                        &[edit],
                        &stamp,
                        &request,
                        env,
                    )
                    .await?;
                    let us = start.elapsed().as_micros();
                    writes.push((i, prose(&saved.snapshot.content).to_owned()));
                    times.push(us);
                    if i == 0 {
                        hot_times.push(us);
                    } else {
                        other_times.push(us);
                    }
                    cell_written += saved.size;
                    *latest = saved.snapshot;
                    *stored = saved.size;
                }
            }
            trace.push(writes);
        }
        let elapsed = day_start.elapsed().as_millis();
        times.sort_unstable();
        hot_times.sort_unstable();
        other_times.sort_unstable();
        // Count only the site directory. Profile keys and test output live elsewhere.
        let f = size(root)?;
        let archive_growth = size(&archive)?.bytes - archive_baseline.bytes;
        // Inspect the payloads actually published into the branch (outside the timed writes).
        let selector = Selector::new().the("xyz.tonk.document.change/bytes".parse()?);
        let stream = branch
            .handle()
            .claims()
            .select(selector)
            .perform(env)
            .await?;
        futures_util::pin_mut!(stream);
        let mut change_rows = 0;
        let mut encoded_bytes = 0;
        while let Some(row) = stream.next().await {
            let fact = row?.to_owned()?;
            let Value::String(encoded) = fact.is else {
                anyhow::bail!("change payload is not text")
            };
            change_rows += 1;
            encoded_bytes += encoded.len();
        }
        let read_start = Instant::now();
        for (entity, snapshot, _) in &blocks {
            let read = session::read(branch.handle(), entity, None, env).await?;
            ensure!(read.heads == snapshot.heads && read.content == snapshot.content);
        }
        let warm_read_all_us = read_start.elapsed().as_micros();
        let reopen_start = Instant::now();
        // New site/branch handles still benefit from the OS filesystem cache.
        let reopened = tonk_cli::site::TonkSite::open_with(root, fixture.config.clone()).await?;
        let reopened_branch = reopened.branch().await?;
        for (entity, snapshot, _) in &blocks {
            let read =
                session::read(reopened_branch.handle(), entity, None, &reopened.operator).await?;
            ensure!(read.heads == snapshot.heads && read.content == snapshot.content);
        }
        let reopen_all_us = reopen_start.elapsed().as_micros();
        println!(
            "WORKLOAD {}",
            json!({
                "seed": seed, "focus_percent": focus, "archive_file_bytes_above_empty":archive_growth, "day": day, "edits": day * rounds * WRITERS,
                "blocks": blocks.len(), "stale_base_edits": stale,
                "text_bytes": blocks.iter().map(|(_,s,_)| prose(&s.content).len()).sum::<usize>(),
                "cell_bytes": blocks.iter().map(|(_,_,n)| n).sum::<usize>(),
                "change_rows": change_rows, "encoded_change_bytes": encoded_bytes,
                "cumulative_cell_writes_bytes": cell_written,
                "site_bytes_above_empty": f.bytes as i64 - baseline.bytes as i64,
                "allocated_bytes_above_empty": f.allocated as i64 - baseline.allocated as i64,
                "files_above_empty": f.files as i64 - baseline.files as i64,
                "inserted_bytes": inserted, "deleted_utf16_units": deleted_units,
                "day_total_ms": elapsed, "save_p50_us": quantile(&times,50),
                "save_p95_us": quantile(&times,95), "save_max_us": times.last(),
                "hot_saves_today": hot_times.len(), "hot_p50_us": quantile(&hot_times,50),
                "other_p50_us": quantile(&other_times,50),
                "warm_read_all_us": warm_read_all_us, "reopen_all_us": reopen_all_us
            })
        );
    }
    replay_plain_dialog(&entities, trace).await
}

/// Replace the original notebook source fact once per recorded save. The caller
/// supplies the resolved text, so the timings cover plain persistence only.
async fn replay_plain_dialog(entities: &[Entity], trace: Vec<Vec<(usize, String)>>) -> Result<()> {
    let fixture = TestSite::new().await?;
    let branch = fixture.site.branch().await?;
    let root = &fixture.site.root;
    let baseline = size(root)?;
    let archive = root.join("main/archive");
    let archive_baseline = size(&archive)?;
    let source: Relation = "xyz.tonk.notebook.block/source".parse()?;
    let mut expected = vec![String::new(); entities.len()];
    let mut edits = 0;
    for (day, writes) in trace.into_iter().enumerate() {
        let mut times = Vec::new();
        for (i, body) in writes {
            let start = Instant::now();
            let mut changes = Changes::new();
            changes.associate(
                source.clone(),
                entities[i].clone(),
                Value::String(body.clone()),
                Pick::Last,
            );
            #[allow(deprecated)] // Same single-publisher path as the document workload.
            branch
                .handle()
                .transaction()
                .integrate(changes)
                .commit()
                .publish()
                .perform(&fixture.site.operator)
                .await?;
            times.push(start.elapsed().as_micros());
            expected[i] = body;
        }
        if day > 0 {
            edits += times.len();
        } else {
            times.clear();
        }
        times.sort_unstable();
        let f = size(root)?;
        let archive_bytes = size(&archive)?.bytes - archive_baseline.bytes;
        let start = Instant::now();
        let reopened = tonk_cli::site::TonkSite::open_with(root, fixture.config.clone()).await?;
        let reopened_branch = reopened.branch().await?;
        for (entity, body) in entities.iter().zip(&expected) {
            let selector = Selector::new().the(source.clone()).of(entity.clone());
            let rows = reopened_branch
                .handle()
                .claims()
                .select(selector)
                .perform(&reopened.operator)
                .await?;
            futures_util::pin_mut!(rows);
            let row = rows
                .next()
                .await
                .ok_or_else(|| anyhow::anyhow!("missing {entity}"))??;
            ensure!(
                row.to_owned()?.is == Value::String(body.clone()) && rows.next().await.is_none(),
                "plain Dialog diverged for {entity} on day {day}"
            );
        }
        let reopen_us = start.elapsed().as_micros();
        println!(
            "PLAIN {}",
            json!({
                "day": day, "edits": edits, "text_bytes": expected.iter().map(String::len).sum::<usize>(),
                "site_bytes_above_empty": f.bytes - baseline.bytes, "archive_file_bytes_above_empty": archive_bytes,
                "allocated_bytes_above_empty": f.allocated - baseline.allocated,
                "save_p50_us": quantile(&times,50), "save_p95_us": quantile(&times,95),
                "reopen_all_us": reopen_us
            })
        );
    }
    Ok(())
}

/// The historical text of every individual edit is an independent oracle.
/// Ten replicas receive different subsets of the history, then catch up in
/// different orders. Check both text and change identity after save/load.
fn fuzz_history(seed: u64, steps: usize) -> Result<()> {
    use std::collections::BTreeSet;
    let mut rng = StdRng::seed_from_u64(seed);
    let mut initial = Document::from_text(
        "Draft café \u{1f980}: verify metrics and review the launch checklist.",
    )?;
    let initial_heads = initial.store_heads();
    let bytes = initial.save();
    let mut peers = (0..WRITERS)
        .map(|_| Document::load(&bytes))
        .collect::<Result<Vec<_>, _>>()?;
    let mut history = Vec::new();
    for step in 0..steps {
        let writer = step % WRITERS;
        if step >= WRITERS && rng.random_bool(0.65) {
            let source = (writer + rng.random_range(1..WRITERS)) % WRITERS;
            let remote = peers[source].save();
            peers[writer].merge(&remote)?;
        }
        let doc = &mut peers[writer];
        let heads = doc.store_heads();
        let base = doc.text(&heads)?;
        let (edit, expected) = gesture(&base, &mut rng);
        let (stamp, request) = identity(0, step, writer);
        let edits = [edit];
        let line = doc.edit_request(&heads, &stamp, &edits, &request)?;
        ensure!(
            line.len() == 1 && doc.text(&line)? == expected,
            "single edit {step} disagrees with string oracle"
        );
        history.push((line.clone(), expected));
        if rng.random_bool(0.35) {
            *doc = Document::load(&doc.save())?;
            let before = doc.store_heads();
            ensure!(
                doc.edit_request(&heads, &stamp, &edits, &request)? == line
                    && doc.store_heads() == before,
                "replay changed history at {step}"
            );
        }
    }
    let packets: Vec<_> = peers.iter_mut().map(Document::save).collect();
    let expected_hashes: BTreeSet<_> = history.iter().map(|(h, _)| h[0].clone()).collect();
    ensure!(
        expected_hashes.len() == steps,
        "distinct gestures collapsed"
    );
    let mut agreed = None;
    for doc in &mut peers {
        let mut order: Vec<_> = (0..WRITERS).collect();
        order.shuffle(&mut rng);
        for i in order {
            doc.merge(&packets[i])?;
        }
        *doc = Document::load(&doc.save())?;
        let heads = doc.store_heads();
        let state = (doc.text(&heads)?, heads);
        let canonical = agreed.get_or_insert_with(|| state.clone());
        ensure!(*canonical == state, "delivery order changed the result");
        let changes = doc.changes(&initial_heads)?;
        ensure!(
            changes
                .iter()
                .map(|c| c.change.clone())
                .collect::<BTreeSet<_>>()
                == expected_hashes,
            "missing or extraneous changes"
        );
    }
    for (heads, expected) in history {
        ensure!(
            peers[0].text(&heads)? == expected,
            "historical text changed"
        );
    }
    Ok(())
}

#[test]
fn fuzz_ten_writer_delivery() -> Result<()> {
    use anyhow::Context;
    let first = number("TONK_FUZZ_SEED", 0)?;
    let seeds = number("TONK_FUZZ_CASES", 4)?;
    let steps = usize::try_from(number("TONK_FUZZ_STEPS", 40)?)?;
    ensure!(seeds > 0 && steps >= WRITERS);
    for offset in 0..seeds {
        let seed = first
            .checked_add(offset)
            .ok_or_else(|| anyhow::anyhow!("seed overflow"))?;
        fuzz_history(seed, steps).with_context(|| {
            format!("TONK_FUZZ_SEED={seed} TONK_FUZZ_CASES=1 TONK_FUZZ_STEPS={steps}")
        })?;
    }
    Ok(())
}
