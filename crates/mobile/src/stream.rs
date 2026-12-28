//! One Server-Sent Events stream per visible screen. It starts with the current state and then
//! sends what changed. A slow reader delays only itself: the next send is composed afresh.
use crate::{
    control::{self, Control},
    routes::{App, authorized, message_json, older_json},
};
use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::sse::{Event, Sse},
};
use futures_util::Stream;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use smaller_talk_application::{LiveSegment, MonitorError};
use std::{collections::HashMap, convert::Infallible, sync::Arc, time::Duration};
use tokio::{
    sync::mpsc,
    time::{Instant, MissedTickBehavior},
};
use uuid::Uuid;

const MAX_STREAMS_PER_DEVICE: usize = 4;
/// Text that is still growing is combined for this long.
const TEXT_BATCH: Duration = Duration::from_millis(100);
/// How often storage is asked whether anything was committed.
const STORAGE_POLL: Duration = Duration::from_millis(500);
const HEARTBEAT: Duration = Duration::from_secs(15);

#[derive(Deserialize)]
pub(crate) struct Screen {
    chat: Option<Uuid>,
}

struct Slot {
    app: App,
    device: Uuid,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut streams = self
            .app
            .streams
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = streams.get_mut(&self.device) {
            *count -= 1;
            if *count == 0 {
                streams.remove(&self.device);
            }
        }
    }
}

pub(crate) async fn open(
    State(app): State<App>,
    headers: HeaderMap,
    Query(screen): Query<Screen>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, StatusCode> {
    let device = authorized(&app, &headers)?;
    {
        let mut streams = app
            .streams
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = streams.entry(device).or_default();
        if *count >= MAX_STREAMS_PER_DEVICE {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        *count += 1;
    }
    let control = app
        .control
        .clone()
        .filter(|_| app.access.has_control(device));
    let slot = Slot { app, device };
    // One event of room: nothing queues up behind a slow socket.
    let (output, events) = mpsc::channel(1);
    tokio::spawn(async move {
        let mut stream = Writer {
            slot,
            output,
            chat: screen.chat,
            control,
            sent: Sent::default(),
        };
        stream.run().await;
    });
    let events = futures_util::stream::unfold(events, |mut events| async move {
        events.recv().await.map(|event| (Ok(event), events))
    });
    Ok(Sse::new(events))
}

/// What this reader already has.
#[derive(Default)]
struct Sent {
    started: bool,
    list: Option<Value>,
    state: Option<Value>,
    messages: HashMap<Uuid, Value>,
    /// Message, generation and bytes of the live text sent.
    live: Option<(Uuid, u64, usize)>,
    pending: bool,
    control: Option<Value>,
}

struct Writer {
    slot: Slot,
    output: mpsc::Sender<Event>,
    chat: Option<Uuid>,
    /// Present for a device allowed to control chats when the stream opened.
    control: Option<Arc<Control>>,
    sent: Sent,
}

/// The connection is done with: closed, revoked, or unable to read.
struct Closed;

impl Writer {
    async fn send(&mut self, name: &str, data: &Value) -> Result<(), Closed> {
        let slot = &self.slot;
        // A change of control closes the stream, so the next one starts with the new rights.
        if !slot.app.access.is_valid(slot.device)
            || (self.control.is_some()
                != (slot.app.control.is_some() && slot.app.access.has_control(slot.device)))
        {
            return Err(Closed);
        }
        let event = Event::default().event(name).data(data.to_string());
        self.output.send(event).await.map_err(|_| Closed)
    }

    async fn run(&mut self) {
        let monitor = self.slot.app.monitor.clone();
        let mut stopping = self.slot.app.stopping.clone();
        // Subscribed before reading, so nothing falls between.
        let mut revisions = monitor.live().subscribe();
        let mut poll = tokio::time::interval(STORAGE_POLL);
        let mut heartbeat = tokio::time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
        poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut version = None;
        let mut seen = *revisions.borrow_and_update();
        let mut last = Instant::now();
        // Set when everything must be read and compared again.
        let mut full = true;
        let mut batch: Option<Instant> = None;
        let output = self.output.clone();
        loop {
            if full {
                full = false;
                batch = None;
                seen = *revisions.borrow_and_update();
                match self.refresh().await {
                    Ok(()) => last = Instant::now(),
                    Err(Closed) => return,
                }
            }
            let due = batch;
            let result = tokio::select! {
                _ = output.closed() => return,
                _ = stopping.changed() => return,
                changed = revisions.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let now = *revisions.borrow_and_update();
                    if now.status != seen.status {
                        full = true;
                    } else if now.text != seen.text && self.chat.is_some() {
                        batch.get_or_insert(last + TEXT_BATCH);
                    }
                    Ok(())
                }
                () = tokio::time::sleep_until(due.unwrap_or_else(Instant::now)), if due.is_some() => {
                    batch = None;
                    seen = *revisions.borrow_and_update();
                    last = Instant::now();
                    self.text().await
                }
                _ = poll.tick() => {
                    let current = monitor.version().await.ok();
                    // A card answered on the Mac after its turn leaves no commit behind.
                    full = current != version || self.sent.pending;
                    version = current;
                    Ok(())
                }
                _ = heartbeat.tick() => self.send("ping", &json!({})).await,
            };
            if result.is_err() {
                return;
            }
        }
    }

    /// Read current state and send the parts that differ.
    async fn refresh(&mut self) -> Result<(), Closed> {
        let mut update = Map::new();
        let monitor = self.slot.app.monitor.clone();
        let failed = match self.chat {
            None => match monitor.overview().await {
                Ok(overview) => {
                    let list = json!({
                        "projects": overview.projects.iter()
                            .map(|p| json!({"id": p.id, "name": p.name}))
                            .collect::<Vec<_>>(),
                        "chats": overview.chats.iter()
                            .map(|c| json!({
                                "id": c.id, "title": c.title, "project": c.project,
                                "parent": c.parent, "updatedAt": c.updated_at_ms,
                                "status": c.status, "queued": c.queued, "attention": c.attention,
                                "lastReply": c.last_reply,
                            }))
                            .collect::<Vec<_>>(),
                    });
                    if self.sent.list.as_ref() != Some(&list) {
                        update.insert("list".into(), list.clone());
                        self.sent.list = Some(list);
                    }
                    if let Some(control) = &self.control {
                        let manage = control::manage_json(control).await.map_err(|_| Closed)?;
                        if self.sent.control.as_ref() != Some(&manage) {
                            update.insert("manage".into(), manage.clone());
                            self.sent.control = Some(manage);
                        }
                    }
                    None
                }
                Err(error) => Some(error),
            },
            Some(chat) => match monitor.detail(chat).await {
                Ok(detail) => {
                    self.sent.pending = !detail.pending.is_empty();
                    let state = json!({
                        "title": detail.title, "status": detail.status, "queued": detail.queued, "updatedAt": detail.updated_at_ms,
                        "paused": detail.paused, "pending": detail.pending, "lastReply": detail.last_reply,
                        "project": detail.project,
                    });
                    if self.sent.state.as_ref() != Some(&state) {
                        update.insert("state".into(), state.clone());
                        self.sent.state = Some(state);
                    }
                    if let Some(control) = &self.control {
                        let chat = control.remote.state(chat).await.map_err(|_| Closed)?;
                        // A card answered after its turn leaves no commit behind.
                        self.sent.pending |= !chat.cards.is_empty();
                        let chat = control::chat_json(&chat);
                        if self.sent.control.as_ref() != Some(&chat) {
                            update.insert("control".into(), chat.clone());
                            self.sent.control = Some(chat);
                        }
                    }
                    let page = &detail.history;
                    // Nothing in common with what was sent: the reader must not splice.
                    let reset = !page
                        .messages
                        .iter()
                        .any(|m| self.sent.messages.contains_key(&m.id));
                    let mut changed = Vec::new();
                    let mut held = HashMap::new();
                    for message in &page.messages {
                        let key = json!([message.text.len(), message.truncated]);
                        if self.sent.messages.get(&message.id) != Some(&key) {
                            changed.push(message_json(message));
                        }
                        held.insert(message.id, key);
                    }
                    if !self.sent.started || !changed.is_empty() {
                        let mut history = json!({"messages": changed, "reset": reset});
                        if reset {
                            history["older"] = older_json(page);
                        }
                        update.insert("history".into(), history);
                    }
                    self.sent.messages = held;
                    if let Some(live) = self.live(detail.live.as_ref()) {
                        update.insert("live".into(), live);
                    }
                    None
                }
                Err(error) => Some(error),
            },
        };
        match failed {
            Some(MonitorError::NotFound) => {
                self.send("gone", &json!({})).await?;
                Err(Closed)
            }
            // The reader reconnects and reads again.
            Some(_) => Err(Closed),
            None if !self.sent.started => {
                self.sent.started = true;
                update.insert("epoch".into(), json!(self.slot.app.epoch));
                self.send("snapshot", &update.into()).await
            }
            None if update.is_empty() => Ok(()),
            None => self.send("update", &update.into()).await,
        }
    }

    /// Only the live text grew.
    async fn text(&mut self) -> Result<(), Closed> {
        let Some(chat) = self.chat else {
            return Ok(());
        };
        let segment = self.slot.app.monitor.live().segment(chat);
        // A segment that went away is reconciled with history by the status change.
        let Some(segment) = segment else {
            return Ok(());
        };
        match self.live(Some(&segment)) {
            Some(live) => self.send("update", &json!({"live": live})).await,
            None => Ok(()),
        }
    }

    /// A suffix when message, generation and offset still match, otherwise the whole text.
    fn live(&mut self, segment: Option<&LiveSegment>) -> Option<Value> {
        let Some(segment) = segment else {
            return self.sent.live.take().map(|_| Value::Null);
        };
        let from = match self.sent.live {
            Some((id, generation, bytes))
                if id == segment.message_id
                    && generation == segment.generation
                    && bytes <= segment.text.len()
                    && segment.text.is_char_boundary(bytes) =>
            {
                if bytes == segment.text.len() {
                    return None;
                }
                bytes
            }
            _ => 0,
        };
        self.sent.live = Some((segment.message_id, segment.generation, segment.text.len()));
        Some(json!({
            "id": segment.message_id,
            "generation": segment.generation,
            "from": from,
            "text": &segment.text[from..],
            "truncated": segment.truncated,
        }))
    }
}
