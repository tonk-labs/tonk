//! [`Easel`]: a view one client is drawn, kept on its branch and sent to
//! the client as the operations that draw it ([`tonk_document::drawing`]).
//!
//! It streams as a query's rows do, through a [`Subscriber`] the client
//! owns: each settle of the branch steps every easel once, the outermost
//! display's first, and sends what changed.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use bytes::Bytes;
use dialog_common::log;
use dialog_repository::Stack;
use tokio::sync::mpsc::UnboundedSender;
use tonk_document::drawing::{Drawing, Drawn, Event, Shown};

use crate::env::SettleProvider;

/// What a client is drawn, and where its frames go.
pub struct Easel {
    /// What an event of the client names it by, in this worker alone.
    id: String,
    shown: Shown,
    client: Option<String>,
    level: u32,
    sender: UnboundedSender<Bytes>,
    /// None until the branch it is of is open.
    drawing: tokio::sync::Mutex<Option<Drawing>>,
}

/// A frame of an easel, as a page reads it.
#[derive(serde::Serialize)]
struct Sent<'a> {
    drawing: &'a str,
    #[serde(flatten)]
    drawn: Drawn,
    /// Why nothing is drawn, or what else there is to say of what is.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    said: Vec<String>,
}

fn id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH);
    let now = now.map(|now| now.as_nanos()).unwrap_or_default();
    format!("{now:x}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

impl Easel {
    pub(crate) fn new(
        shown: Shown,
        client: Option<String>,
        level: u32,
        sender: UnboundedSender<Bytes>,
    ) -> Arc<Easel> {
        Arc::new(Easel {
            id: id(),
            shown,
            client,
            level,
            sender,
            drawing: tokio::sync::Mutex::new(None),
        })
    }

    fn send(&self, drawn: Drawn, said: Vec<String>) {
        let drawing = &self.id;
        let sent = Sent {
            drawing,
            drawn,
            said,
        };
        match serde_json::to_vec(&sent) {
            Ok(bytes) => drop(self.sender.send(Bytes::from(bytes))),
            Err(error) => log!("[reactor] failed to serialize a drawing: {error}"),
        }
    }

    /// Send the client what changed since the last step.
    async fn step<Env: SettleProvider>(&self, stack: &Stack, env: &Env) {
        let mut drawing = self.drawing.lock().await;
        if drawing.is_none() {
            match Drawing::new(stack.clone(), &self.shown) {
                Ok(made) => *drawing = Some(made),
                Err(error) => return self.failed(&error),
            }
        }
        let Some(drawing) = drawing.as_mut() else {
            return;
        };
        match drawing.step(env).await {
            Ok(Some(drawn)) => self.send(drawn, drawing.told()),
            Ok(None) => {}
            Err(error) => self.failed(&error),
        }
    }

    fn failed(&self, error: &tonk_document::Failed) {
        let reason = format!("{} was not drawn: {error}", self.shown.relation());
        log!("[reactor] {reason}");
        let failed = serde_json::json!({ "control": "draw-failed", "reason": reason });
        let _ = self.sender.send(Bytes::from(failed.to_string()));
    }

    /// The document an event of the client's stands for, or none where the
    /// client had not applied every operation when it fired.
    pub async fn fired(&self, event: &Event) -> Result<Option<String>, tonk_document::Failed> {
        match self.drawing.lock().await.as_mut() {
            Some(drawing) => drawing.send(event),
            None => Ok(None),
        }
    }

    /// Put back what the client typed or ticked where nothing drawn since
    /// answered the event it fired.
    pub async fn settled(&self) {
        if let Some(drawing) = self.drawing.lock().await.as_mut()
            && let Some(drawn) = drawing.restore()
        {
            self.send(drawn, Vec::new());
        }
    }
}

/// The easels of a branch, each held as long as its client reads it.
#[derive(Default)]
pub(crate) struct Easels(parking_lot::Mutex<Vec<Weak<Easel>>>);

impl Easels {
    pub(crate) fn add(&self, easel: &Arc<Easel>) {
        self.0.lock().push(Arc::downgrade(easel));
    }

    pub(crate) fn clear(&self) {
        self.0.lock().clear();
    }

    pub(crate) fn retain<F: Fn(&str) -> bool>(&self, keep: F) {
        self.0.lock().retain(|easel| {
            let easel = easel.upgrade();
            easel.is_some_and(|easel| easel.client.as_deref().is_none_or(&keep))
        });
    }

    /// The easel `id` names, where it is `client`'s.
    pub(crate) fn find(&self, id: &str, client: Option<&str>) -> Option<Arc<Easel>> {
        let easels = self.0.lock();
        let mut held = easels.iter().filter_map(Weak::upgrade);
        held.find(|easel| easel.id == id && easel.client.as_deref() == client)
    }

    pub(crate) async fn step<Env: SettleProvider>(&self, stack: &Stack, env: &Env) {
        let mut held: Vec<Arc<Easel>> = {
            let mut easels = self.0.lock();
            easels.retain(|easel| easel.upgrade().is_some_and(|on| !on.sender.is_closed()));
            easels.iter().filter_map(Weak::upgrade).collect()
        };
        held.sort_by_key(|easel| easel.level);
        for easel in held {
            easel.step(stack, env).await;
        }
    }
}
