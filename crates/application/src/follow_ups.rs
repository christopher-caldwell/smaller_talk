//! The reply an agent starts by itself when background work it started ends.
//!
//! Claude reports a background command's end by starting a turn of its own, often after the
//! chat's turn has finished. Nothing reads the parked process then, so that reply would never
//! show. The infrastructure says which chat's process started one; this queues an entry for
//! it like any message, marked so the turn shows Claude's reply instead of sending the text.

use std::sync::Arc;

use smaller_talk_domain::{Draft, MessageOrigin, OriginKind};
use uuid::Uuid;

use crate::{DiagnosticEvent, LinkStore, QueueCoordinator, error_chain};

/// What the marked entry says. It is never sent while the reply it marks can still be shown;
/// after a restart that reply is gone, and this is what Claude reads instead.
pub const BACKGROUND_FOLLOW_UP_TEXT: &str =
    "A background task you started has finished. Report its outcome if you have not already.";

pub struct BackgroundFollowUps {
    store: Arc<dyn LinkStore>,
    queue: QueueCoordinator,
}

impl BackgroundFollowUps {
    pub fn new(store: Arc<dyn LinkStore>, queue: QueueCoordinator) -> Self {
        Self { store, queue }
    }

    /// Queue the entry that shows the reply `chat`'s agent just started by itself.
    pub async fn deliver(&self, chat: Uuid) {
        let id = Uuid::new_v4();
        let origin = MessageOrigin {
            message_id: id,
            chat_id: chat,
            origin_chat_id: chat,
            kind: OriginKind::BackgroundFollowUp,
        };
        if let Err(error) = self.store.record_origin(&origin).await {
            DiagnosticEvent::new("follow_up", "origin_failed")
                .chat(chat)
                .detail(error_chain(&error))
                .record();
            return;
        }
        let draft = Draft {
            text: BACKGROUND_FOLLOW_UP_TEXT.into(),
            ..Default::default()
        };
        let outcome = self.queue.enqueue_follow_up(chat, id, draft).await;
        let queued = matches!(outcome, Ok(true));
        if !queued {
            let _ = self.store.forget_origin(id).await;
        }
        let event = DiagnosticEvent::new("follow_up", "follow_up_received")
            .chat(chat)
            .fact("queued", queued);
        match outcome {
            Err(error) => event.detail(error.to_string()).record(),
            Ok(_) => event.record(),
        }
    }
}
