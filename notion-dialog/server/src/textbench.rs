//! Replays a text-store benchmark trace (see research/notion-dialog-automerge-text)
//! against one `NOTION_TEXT_STORE` mode. Run with:
//!
//! TEXTBENCH_TRACE=… TEXTBENCH_MODE=am-changes TEXTBENCH_DIR=… TEXTBENCH_OUT=… \
//!   cargo test --release -p notion-dialog textbench -- --ignored --nocapture

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::time::Instant;

    use serde_json::{Value as Json, json};

    use crate::commands::run;
    use crate::model::App;
    use crate::store::Store;
    use crate::text::Mode;

    /// What one writer last read of one block, as a tab holds it.
    #[derive(Clone, Default)]
    struct View {
        text: String,
        heads: Option<String>,
        base_text: String,
        /// How many saves the block had when this was read or saved.
        seen: usize,
    }

    /// Where a typing writer is.
    struct Typist {
        caret: usize,
        marker: String,
        typed: usize,
        next: usize,
        finished: Vec<String>,
    }

    fn dir_size(path: &std::path::Path) -> (u64, u64) {
        use std::os::unix::fs::MetadataExt as _;
        let (mut len, mut alloc) = (0, 0);
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                let meta = match entry.metadata() {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                if meta.is_dir() {
                    let (l, a) = dir_size(&entry.path());
                    len += l;
                    alloc += a;
                } else if meta.is_file() {
                    len += meta.len();
                    alloc += meta.blocks() * 512;
                }
            }
        }
        (len, alloc)
    }

    fn rss_kb() -> u64 {
        let Ok(out) = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
        else {
            return 0;
        };
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .unwrap_or(0)
    }

    fn is_marker(word: &str) -> bool {
        word.contains("<m")
    }

    /// The text after `op`, applied to `text` as the writer sees it, or
    /// `None` when the op has nothing to act on.
    fn edit(text: &str, op: &Json) -> Option<String> {
        let mut words: Vec<String> = text.split(' ').map(str::to_owned).collect();
        let at = op["at"].as_f64().unwrap();
        let tok = op["tok"].as_str().unwrap_or_default();
        match op["op"].as_str().unwrap() {
            "ins" => {
                let i = ((at * (words.len() + 1) as f64) as usize).min(words.len());
                words.insert(i, tok.to_owned());
            }
            kind => {
                let plain: Vec<usize> = (0..words.len())
                    .filter(|&i| !is_marker(&words[i]))
                    .collect();
                if plain.len() < 4 {
                    return None;
                }
                let i = plain[((at * plain.len() as f64) as usize).min(plain.len() - 1)];
                if kind == "rep" {
                    words[i] = tok.to_owned();
                } else {
                    words.remove(i);
                }
            }
        }
        Some(words.join(" "))
    }

    /// Where `caret` in `old` is in `new`: after the same text before it,
    /// at the occurrence nearest to where it was.
    fn remap(old: &str, caret: usize, new: &str) -> usize {
        let mut start = caret.saturating_sub(16);
        while !old.is_char_boundary(start) {
            start += 1;
        }
        let anchor = &old[start..caret];
        if anchor.is_empty() {
            return caret.min(new.len());
        }
        new.match_indices(anchor)
            .map(|(i, _)| i + anchor.len())
            .min_by_key(|&i| i.abs_diff(caret))
            .unwrap_or(new.len())
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn textbench() {
        let env = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
        let trace = std::fs::read_to_string(env("TEXTBENCH_TRACE")).unwrap();
        let mode_name = env("TEXTBENCH_MODE");
        // `<mode>+cache` keeps recent versions; `plain-matched` replays the
        // merged texts another run recorded (TEXTBENCH_REPLAY).
        let cached = mode_name.ends_with("+cache");
        crate::text::CACHE.store(cached, std::sync::atomic::Ordering::Relaxed);
        let replay = std::env::var("TEXTBENCH_REPLAY")
            .ok()
            .map(|p| std::fs::read_to_string(p).unwrap());
        let mut record = std::env::var("TEXTBENCH_RECORD")
            .ok()
            .map(|p| std::fs::File::create(p).unwrap());
        let mode = match mode_name.trim_end_matches("+cache") {
            "plain" | "plain-matched" => Mode::Plain,
            "rebase" => Mode::Rebase,
            "am-changes" => Mode::AmChanges,
            "am-doc" => Mode::AmDoc,
            other => panic!("unknown mode {other}"),
        };
        let dir = env("TEXTBENCH_DIR");
        let _ = std::fs::remove_dir_all(&dir);
        let mut out = std::fs::File::create(env("TEXTBENCH_OUT")).unwrap();
        let mut emit = |row: Json| writeln!(out, "{row}").unwrap();
        let profiling = std::env::var("TEXTBENCH_PROFILE").is_ok();
        crate::text::profile::ON.store(profiling, std::sync::atomic::Ordering::Relaxed);

        let mut ops = trace
            .lines()
            .map(|l| serde_json::from_str::<Json>(l).unwrap());
        let header = ops.next().unwrap();
        let texts: Vec<String> = header["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b.as_str().unwrap().to_owned())
            .collect();
        let writers = header["writers"].as_u64().unwrap() as usize;
        let ids: Vec<String> = (0..texts.len())
            .map(|i| format!("benchblk{i:04}"))
            .collect();

        let open = async || App::new(Store::open(&dir).await.unwrap().with_text_mode(mode));
        let mut app = open().await;
        let (empty, empty_alloc) = dir_size(std::path::Path::new(&dir));
        let blocks: Vec<Json> = ids
            .iter()
            .zip(&texts)
            .map(|(id, text)| json!({"id": id, "type": "paragraph", "text": text}))
            .collect();
        run(
            &app,
            "create_page",
            json!({"id": "benchpage001", "title": "Bench", "blocks": blocks}),
        )
        .await
        .unwrap();

        let read = async |app: &App| -> Vec<(String, Option<String>)> {
            let page = run(app, "get_page", json!({"id": "benchpage001"}))
                .await
                .unwrap();
            page["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| {
                    (
                        b["text"].as_str().unwrap().to_owned(),
                        b["heads"].as_str().map(str::to_owned),
                    )
                })
                .collect()
        };
        let mut saves_to = vec![0usize; ids.len()];
        let mut views = vec![vec![View::default(); ids.len()]; writers];
        let refresh =
            |view: &mut Vec<View>, now: &[(String, Option<String>)], saves_to: &[usize]| {
                for (b, (text, heads)) in now.iter().enumerate() {
                    view[b] = View {
                        text: text.clone(),
                        heads: heads.clone(),
                        base_text: text.clone(),
                        seen: saves_to[b],
                    };
                }
            };
        let now = read(&app).await;
        for view in views.iter_mut() {
            refresh(view, &now, &saves_to);
        }
        let mut typists: Vec<Typist> = (0..writers)
            .map(|_| Typist {
                caret: usize::MAX,
                marker: String::new(),
                typed: 0,
                next: 1,
                finished: Vec::new(),
            })
            .collect();
        let mut inserted: Vec<String> = Vec::new();
        let mut day = 0;
        let mut skipped = 0;
        let started = Instant::now();

        let ops: Box<dyn Iterator<Item = Json>> = match &replay {
            Some(lines) => Box::new(
                lines
                    .lines()
                    .map(|l| serde_json::from_str::<Json>(l).unwrap()),
            ),
            None => Box::new(ops),
        };
        for op in ops {
            // A recorded merged text, saved as it is.
            if let Some(text) = op.get("text").and_then(Json::as_str) {
                let b = op["b"].as_u64().unwrap() as usize;
                let t = Instant::now();
                run(&app, "update_block", json!({"id": ids[b], "text": text}))
                    .await
                    .unwrap();
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                saves_to[b] += 1;
                emit(
                    json!({"kind": "save", "mode": mode_name, "day": day + 1, "w": 0, "b": b, "stale": false, "ms": ms}),
                );
                continue;
            }
            if let Some(who) = op.get("refresh") {
                let now = read(&app).await;
                match who.as_u64() {
                    Some(w) => {
                        let w = w as usize;
                        // A typist keeps its place across the reload.
                        let old = views[w][0].text.clone();
                        refresh(&mut views[w], &now, &saves_to);
                        let t = &mut typists[w];
                        if t.caret != usize::MAX {
                            t.caret = remap(&old, t.caret, &views[w][0].text);
                        }
                    }
                    None => {
                        for view in views.iter_mut() {
                            refresh(view, &now, &saves_to);
                        }
                    }
                }
                continue;
            }
            if let Some(d) = op.get("checkpoint") {
                day = d.as_u64().unwrap();
                if let Some(rec) = record.as_mut() {
                    writeln!(rec, "{}", json!({"checkpoint": day})).unwrap();
                }
                let before = read(&app).await;
                let (len, alloc) = dir_size(std::path::Path::new(&dir));
                let mut warm = Vec::new();
                for _ in 0..10 {
                    let t = Instant::now();
                    run(&app, "get_page", json!({"id": "benchpage001"}))
                        .await
                        .unwrap();
                    warm.push(t.elapsed().as_secs_f64() * 1000.0);
                }
                warm.sort_by(f64::total_cmp);
                let t = Instant::now();
                run(&app, "page_history", json!({"id": "benchpage001"}))
                    .await
                    .unwrap();
                let history = t.elapsed().as_secs_f64() * 1000.0;
                drop(app);
                let t = Instant::now();
                app = open().await;
                let opened = t.elapsed().as_secs_f64() * 1000.0;
                let t = Instant::now();
                let after = read(&app).await;
                let cold = t.elapsed().as_secs_f64() * 1000.0;
                assert_eq!(
                    before, after,
                    "the store reads back what it held before reopening"
                );
                emit(json!({
                    "kind": "day", "mode": mode_name, "day": day,
                    "bytes": len - empty, "alloc": alloc - empty_alloc,
                    "text_bytes": after.iter().map(|(t, _)| t.len()).sum::<usize>(),
                    "page_warm_ms": warm[5], "history_ms": history,
                    "reopen_ms": opened, "page_cold_ms": cold, "rss_kb": rss_kb(),
                    "elapsed_s": started.elapsed().as_secs_f64(),
                }));
                continue;
            }
            let w = op["w"].as_u64().unwrap() as usize;
            let b = op["b"].as_u64().unwrap() as usize;
            let view = views[w][b].clone();
            let text = if op["op"] == "type" {
                let t = &mut typists[w];
                if t.caret == usize::MAX || t.caret > view.text.len() {
                    let start = op["start"].as_f64().unwrap();
                    t.caret = remap(
                        &view.text,
                        ((view.text.len() as f64) * start) as usize,
                        &view.text,
                    );
                }
                if t.typed == t.marker.len() {
                    if !t.marker.is_empty() {
                        t.finished.push(t.marker.trim().to_owned());
                    }
                    t.marker = format!(" <w{w}:{:04}>", t.next);
                    t.next += 1;
                    t.typed = 0;
                }
                let n = (op["chars"].as_u64().unwrap() as usize).min(t.marker.len() - t.typed);
                let chunk = &t.marker[t.typed..t.typed + n];
                let mut text = view.text.clone();
                text.insert_str(t.caret, chunk);
                t.caret += n;
                t.typed += n;
                text
            } else {
                match edit(&view.text, &op) {
                    Some(text) => {
                        if op["op"] == "ins" {
                            inserted.push(
                                op["tok"]
                                    .as_str()
                                    .unwrap()
                                    .split(' ')
                                    .next()
                                    .unwrap()
                                    .to_owned(),
                            );
                        }
                        text
                    }
                    None => {
                        skipped += 1;
                        continue;
                    }
                }
            };
            let mut args = json!({"id": ids[b], "text": text});
            match mode {
                Mode::Rebase => args["base_text"] = json!(view.base_text),
                Mode::AmChanges | Mode::AmDoc => {
                    if let Some(heads) = &view.heads {
                        args["base"] = json!(heads);
                    }
                }
                Mode::Plain => {}
            }
            let stale = view.seen != saves_to[b];
            crate::text::profile::drain();
            let t = Instant::now();
            let answer = run(&app, "update_block", args).await.unwrap();
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            saves_to[b] += 1;
            if let Some(rec) = record.as_mut() {
                let now = answer["text"].as_str().unwrap_or(&text);
                writeln!(rec, "{}", json!({"b": b, "text": now})).unwrap();
            }
            views[w][b] = View {
                heads: answer["heads"].as_str().map(str::to_owned).or(view.heads),
                base_text: text.clone(),
                text,
                seen: saves_to[b],
            };
            let mut row = json!({"kind": "save", "mode": mode_name, "day": day + 1, "w": w, "b": b, "stale": stale, "ms": ms});
            if profiling {
                let mut stages = serde_json::Map::new();
                for (stage, ms) in crate::text::profile::drain() {
                    let total = stages.entry(stage).or_insert(json!(0.0));
                    *total = json!(total.as_f64().unwrap() + ms);
                }
                row["stages"] = Json::Object(stages);
            }
            emit(row);
        }

        let finals = read(&app).await;
        let all: String = finals
            .iter()
            .map(|(t, _)| t.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let mut expected = inserted.clone();
        for t in &typists {
            expected.extend(t.finished.iter().cloned());
        }
        let kept = expected.iter().filter(|m| all.contains(m.as_str())).count();
        let missing: Vec<&String> = expected
            .iter()
            .filter(|m| !all.contains(m.as_str()))
            .collect();
        if std::env::var("TEXTBENCH_DEBUG").is_ok() {
            println!("missing {missing:?}");
            println!("final {all}");
        }
        emit(json!({
            "kind": "end", "mode": mode_name, "expected": expected.len(), "kept": kept,
            "skipped": skipped, "rss_kb": rss_kb(), "elapsed_s": started.elapsed().as_secs_f64(),
        }));
        println!("{mode_name}: kept {kept} of {} markers", expected.len());
    }
}
