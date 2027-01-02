//! What a person did that was not saved, with no page left to say so.
//!
//! A page that is closed sends what was typed in it last, and hears no answer.
//! Where that is refused, it is kept on this device until the next page that
//! shows the same place says it. It is a notice, and no copy of the data: it
//! goes to no space and no server.

use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify, futures::Notified};

/// How many are kept. The oldest go first.
const MOST: usize = 100;

/// How much is kept of what was typed at once, in characters.
const LONGEST: usize = 2_000;

/// How long one is kept that nobody comes to read, in milliseconds.
const MAX_AGE_MS: u64 = 30 * 24 * 60 * 60 * 1_000;

/// One thing that was not saved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Unsaved {
    /// Where it was done.
    place: String,
    /// What is said of it.
    said: String,
    at: u64,
    /// The event it is said of, which may come again and be saved then.
    #[serde(default)]
    event: Option<String>,
}

/// Somebody may be there already when one is kept.
static KEPT: Notify = Notify::const_new();

/// Done when another is kept from now on.
pub(super) fn another() -> Notified<'static> {
    KEPT.notified()
}

/// What this worker knows of them: nothing until they are first asked for.
static UNSAVED: Mutex<Option<Vec<Unsaved>>> = Mutex::const_new(None);

/// Keep `said` of `event` until somebody is at `place` to read it.
pub(super) async fn keep(place: String, said: &str, event: Option<String>) {
    let mut held = UNSAVED.lock().await;
    let unsaved = match &mut *held {
        Some(unsaved) => unsaved,
        none => none.insert(storage::read().await),
    };
    let now = super::sync::now_millis() as u64;
    add(unsaved, place, said, event, now);
    storage::write(unsaved).await;
    KEPT.notify_waiters();
}

/// `event` is saved after all, or its page says what became of it.
pub(super) async fn forget(event: &str) {
    let mut held = UNSAVED.lock().await;
    let unsaved = match &mut *held {
        Some(unsaved) => unsaved,
        none => none.insert(storage::read().await),
    };
    let before = unsaved.len();
    unsaved.retain(|one| one.event.as_deref() != Some(event));
    if unsaved.len() != before {
        storage::write(unsaved).await;
    }
}

/// What was not saved at `place`, each with its event. It is said once.
pub(super) async fn take(place: &str) -> Vec<(String, Option<String>)> {
    let mut held = UNSAVED.lock().await;
    let unsaved = match &mut *held {
        Some(unsaved) => unsaved,
        none => none.insert(storage::read().await),
    };
    let taken = remove(unsaved, place, super::sync::now_millis() as u64);
    if !taken.is_empty() {
        storage::write(unsaved).await;
    }
    taken
}

fn add(unsaved: &mut Vec<Unsaved>, place: String, said: &str, event: Option<String>, now: u64) {
    let said = match said.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", &said[..end]),
        None => said.to_owned(),
    };
    // An event that came twice is said once.
    let twice = |one: &Unsaved| one.place == place && one.said == said && one.event == event;
    if unsaved.iter().any(twice) {
        return;
    }
    let at = now;
    unsaved.push(Unsaved {
        place,
        said,
        at,
        event,
    });
    let over = unsaved.len().saturating_sub(MOST);
    unsaved.drain(..over);
}

fn remove(unsaved: &mut Vec<Unsaved>, place: &str, now: u64) -> Vec<(String, Option<String>)> {
    let there = unsaved.extract_if(.., |one| one.place == place);
    let fresh = there.filter(|one| now.saturating_sub(one.at) <= MAX_AGE_MS);
    fresh.map(|one| (one.said, one.event)).collect()
}

/// Beside the browser's caches, as a worker's session is handed to the next.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod storage {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Cache, CacheStorage, Response};

    use super::Unsaved;

    /// Outside the lifecycle cache grammar, so generation pruning keeps it.
    const CACHE: &str = "TONK_UNSAVED";
    const KEY: &str = "/__tonk/unsaved";

    async fn cache() -> Result<Cache, JsValue> {
        let caches: CacheStorage =
            js_sys::Reflect::get(&js_sys::global(), &"caches".into())?.dyn_into()?;
        JsFuture::from(caches.open(CACHE)).await?.dyn_into()
    }

    /// Those that are stored. What cannot be read is none.
    pub(super) async fn read() -> Vec<Unsaved> {
        let read = async {
            let found = JsFuture::from(cache().await?.match_with_str(KEY)).await?;
            if found.is_undefined() {
                return Ok(None);
            }
            let response: Response = found.dyn_into()?;
            Ok::<_, JsValue>(JsFuture::from(response.text()?).await?.as_string())
        };
        let text = read.await.unwrap_or_else(|error| {
            tonk_common::log!("what was not saved is not read: {error:?}");
            None
        });
        let read = text.and_then(|text| serde_json::from_str(&text).ok());
        read.unwrap_or_default()
    }

    pub(super) async fn write(unsaved: &[Unsaved]) {
        let write = async {
            let cache = cache().await?;
            if unsaved.is_empty() {
                return JsFuture::from(cache.delete_with_str(KEY)).await;
            }
            let text = serde_json::to_string(unsaved).map_err(|error| error.to_string())?;
            let response = Response::new_with_opt_str(Some(&text))?;
            JsFuture::from(cache.put_with_str(KEY, &response)).await
        };
        if let Err(error) = write.await {
            tonk_common::log!("what was not saved is not kept: {error:?}");
        }
    }
}

/// A native worker is not stopped between two pages: its memory does.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod storage {
    use super::Unsaved;

    pub(super) async fn read() -> Vec<Unsaved> {
        Vec::new()
    }

    pub(super) async fn write(_: &[Unsaved]) {}
}

#[cfg(test)]
mod tests {
    #[cfg(target_arch = "wasm32")]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test_configure!(run_in_service_worker);

    use super::*;

    fn removed(unsaved: &mut Vec<Unsaved>, place: &str, now: u64) -> Vec<String> {
        let removed = remove(unsaved, place, now).into_iter();
        removed.map(|(said, _)| said).collect()
    }

    #[dialog_common::test]
    fn it_says_each_once_where_it_was_done() {
        let mut unsaved = Vec::new();
        add(&mut unsaved, "a".into(), "one", None, 1);
        add(&mut unsaved, "b".into(), "other", None, 2);
        add(&mut unsaved, "a".into(), "two", None, 3);
        assert_eq!(removed(&mut unsaved, "a", 4), ["one", "two"]);
        assert!(remove(&mut unsaved, "a", 4).is_empty());
        assert_eq!(removed(&mut unsaved, "b", 4), ["other"]);
    }

    #[dialog_common::test]
    fn it_keeps_the_last_of_many_and_the_beginning_of_a_long_one() {
        let mut unsaved = Vec::new();
        for number in 0..MOST + 1 {
            add(&mut unsaved, "a".into(), &number.to_string(), None, 1);
        }
        let kept = removed(&mut unsaved, "a", 1);
        assert_eq!((kept.len(), kept[0].as_str()), (MOST, "1"));

        add(&mut unsaved, "a".into(), &"é".repeat(LONGEST + 1), None, 1);
        let kept = removed(&mut unsaved, "a", 1);
        assert_eq!(kept, [format!("{}…", "é".repeat(LONGEST))]);
    }

    #[dialog_common::test]
    fn it_says_an_event_that_came_twice_once() {
        let mut unsaved = Vec::new();
        for (event, now) in [("one", 1), ("two", 2), ("one", 90_000)] {
            add(&mut unsaved, "a".into(), "Oats", Some(event.into()), now);
        }
        assert_eq!(removed(&mut unsaved, "a", 90_000), ["Oats", "Oats"]);
    }

    #[dialog_common::test]
    fn it_says_nothing_of_long_ago() {
        let mut unsaved = Vec::new();
        add(&mut unsaved, "a".into(), "old", None, 1);
        assert!(remove(&mut unsaved, "a", 2 + MAX_AGE_MS).is_empty());
        assert!(unsaved.is_empty());
    }

    /// What a worker keeps is there for the one after it.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[dialog_common::test]
    async fn it_is_there_for_the_next_worker() {
        keep("here".into(), "Oats", None).await;
        *UNSAVED.lock().await = None;
        assert_eq!(take("here").await, [("Oats".to_owned(), None)]);
        *UNSAVED.lock().await = None;
        assert!(take("here").await.is_empty());

        keep("here".into(), "Rye", Some("one".into())).await;
        *UNSAVED.lock().await = None;
        forget("one").await;
        *UNSAVED.lock().await = None;
        assert!(take("here").await.is_empty());
    }
}
