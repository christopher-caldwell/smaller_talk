use super::*;
use smaller_talk_application::readable_reply;

pub(super) type DisplayData = (
    Vec<FinalAnswer>,
    Vec<ResponseVariant>,
    HashMap<Uuid, Option<i64>>,
);

#[derive(Default)]
struct Shortened {
    text: String,
    showing: bool,
}

#[derive(Default)]
pub(super) struct RewriteUi {
    pub sources: HashMap<Uuid, String>,
    /// Assistant messages that ended a successful turn, the only replies Read aloud accepts.
    pub completed: HashMap<Uuid, Option<i64>>,
    variants: HashMap<Uuid, Shortened>,
    pending: std::collections::HashSet<Uuid>,
    errors: HashMap<Uuid, String>,
    pub support: HashMap<Provider, Result<(), String>>,
}
impl ChatsView {
    pub(super) fn clear_variants(&mut self) {
        self.rewriting.variants.clear();
    }
    pub(super) fn release_response_display(&mut self, messages: Vec<Message>) {
        for message in messages {
            self.origins.remove(&message.id);
            self.rewriting.sources.remove(&message.id);
            self.rewriting.completed.remove(&message.id);
            self.rewriting.variants.remove(&message.id);
            self.rewriting.errors.remove(&message.id);
        }
    }
    pub(super) fn load_response_display(&self, chat: Uuid) {
        let store = self.services.display.clone();
        let sender = self.sender.clone();
        self.services.runtime.spawn(async move {
            let result = async {
                Ok((
                    store.final_answers(chat).await.map_err(|e| e.to_string())?,
                    store.variants(chat).await.map_err(|e| e.to_string())?,
                    store
                        .completed_replies(chat)
                        .await
                        .map_err(|e| e.to_string())?,
                ))
            }
            .await;
            let _ = sender.send(UiEvent::DisplayLoaded(chat, result));
        });
    }
    pub(super) fn response_display_loaded(
        &mut self,
        chat: Uuid,
        result: Result<DisplayData, String>,
        cx: &mut Context<Self>,
    ) {
        if !self.states.get(&chat).is_some_and(|s| s.loaded) {
            return;
        }
        match result {
            Ok((sources, variants, completed)) => {
                self.rewriting.completed.extend(completed);
                for source in sources {
                    self.rewriting
                        .sources
                        .insert(source.message_id, source.text);
                }
                for variant in variants {
                    if self.variant_matches(&variant) {
                        self.rewriting
                            .variants
                            .entry(variant.message_id)
                            .or_default()
                            .text = variant.text;
                    }
                }
            }
            Err(error) => self.banner = Some(error),
        }
        cx.notify();
    }
    // Validate on arrival. Final answers are immutable and changing models clears variants.
    fn variant_matches(&self, v: &ResponseVariant) -> bool {
        v.prompt_version == REWRITE_PROMPT_VERSION
            && self
                .rewriting
                .sources
                .get(&v.message_id)
                .is_some_and(|s| source_hash(s) == v.source_hash)
            && self
                .app_settings
                .rewrite_model
                .as_ref()
                .is_some_and(|s| s.provider == v.provider && s.model.as_ref() == Some(&v.model))
    }
    /// Show a shortened version of a saved final answer, as a click on Show shortened does.
    #[cfg(test)]
    pub(super) fn show_shortened_for_test(&mut self, message: &Message, text: &str) {
        self.rewriting
            .sources
            .insert(message.id, message.body.clone());
        self.rewriting.variants.insert(
            message.id,
            Shortened {
                text: text.into(),
                showing: true,
            },
        );
    }
    pub(crate) fn showing_shortened(&self, message: Uuid) -> bool {
        self.rewriting
            .variants
            .get(&message)
            .is_some_and(|v| v.showing)
    }
    /// The selectable text and optional chip shown instead of a stored payload.
    pub(crate) fn displayed_response(&self, message: &Message) -> (String, Option<String>) {
        if message.role == MessageRole::User
            && let Some(origin) = self.origins.get(&message.id)
        {
            // An agent's note shows only what that agent wrote; later sections of a merged
            // note are shown under ids of their own.
            let text = crate::notes::sections(origin.kind, &message.body)
                .swap_remove(0)
                .body;
            return (text, None);
        }
        if message.role == MessageRole::User {
            if let Some(result) = crate::run::parse_result(&message.body) {
                return (String::new(), Some(result.label()));
            }
            let (text, comments) = crate::browser::split_comments(&message.body);
            return (
                super::model_notes::display(text),
                (comments > 0).then(|| crate::browser::annotation_count_label(comments)),
            );
        }
        if let Some(variant) = self.rewriting.variants.get(&message.id)
            && variant.showing
            && let Some(source) = self.rewriting.sources.get(&message.id)
            && let Some(prefix) = message.body.strip_suffix(source)
        {
            let shown = format!("{prefix}{}", variant.text);
            return (readable_reply(&shown).into_owned(), None);
        }
        (readable_reply(&message.body).into_owned(), None)
    }
    pub(super) fn maybe_shorten_latest(&mut self, chat: Uuid, cx: &mut Context<Self>) {
        if !self.app_settings.automatic_shortening {
            return;
        }
        if !self.app_settings.rewrite_model.as_ref().is_some_and(|s| {
            self.app_settings.provider(s.provider).enabled
                && self
                    .rewriting
                    .support
                    .get(&s.provider)
                    .is_some_and(|r| r.is_ok())
        }) {
            return;
        }
        if let Some(message) = self
            .states
            .get(&chat)
            .and_then(|s| s.messages.last())
            .map(|m| m.id)
            && self
                .rewriting
                .sources
                .get(&message)
                .is_some_and(|s| prose_words(s) > AUTO_SHORTEN_WORDS)
        {
            self.request_shorten(chat, message, cx);
        }
    }
    fn request_shorten(&mut self, chat: Uuid, message: Uuid, cx: &mut Context<Self>) {
        if self.chat_archived(chat) {
            return;
        }
        if self.rewriting.pending.contains(&message) {
            return;
        }
        let Some(settings) = self.app_settings.rewrite_model.clone() else {
            return;
        };
        let support = self
            .rewriting
            .support
            .get(&settings.provider)
            .and_then(|r| r.as_ref().err());
        if let Some(error) = support {
            self.rewriting.errors.insert(message, error.clone());
            cx.notify();
            return;
        }
        self.rewriting.pending.insert(message);
        self.rewriting.errors.remove(&message);
        let rewriter = self.services.rewriter.clone();
        let sender = self.sender.clone();
        self.services.runtime.spawn(async move {
            let result = rewriter
                .shorten(ShortenInput {
                    chat_id: chat,
                    message_id: message,
                    settings,
                })
                .await
                .map_err(|e| e.to_string());
            let _ = sender.send(UiEvent::Rewritten(chat, message, result));
        });
        cx.notify();
    }
    pub(super) fn rewrite_result(
        &mut self,
        chat: Uuid,
        message: Uuid,
        result: Result<ResponseVariant, String>,
        cx: &mut Context<Self>,
    ) {
        self.rewriting.pending.remove(&message);
        if !self.rewriting.sources.contains_key(&message) {
            return;
        }
        match result {
            Ok(variant) if variant.message_id == message && self.variant_matches(&variant) => {
                let safe = self.active() == Some(chat)
                    && !self.settings_open
                    && self.states.get(&chat).is_some_and(|s| {
                        s.follow
                            && s.activity.is_none()
                            && s.messages.last().is_some_and(|m| m.id == message)
                            && !s.selection.borrow().has_selection()
                            && !s.rich.values().any(|view| view.read(cx).has_selection())
                    });
                self.rewriting.variants.insert(
                    message,
                    Shortened {
                        text: variant.text,
                        showing: safe,
                    },
                );
                if safe {
                    self.remeasure_message(chat, message);
                }
            }
            Ok(_) => {}
            Err(error) => {
                self.rewriting.errors.insert(message, error);
            }
        }
        cx.notify();
    }
    pub(crate) fn render_rewrite_controls(
        &self,
        chat: Uuid,
        message: Uuid,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let time = self
            .rewriting
            .completed
            .get(&message)
            .copied()
            .flatten()
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|at| {
                div().text_size(px(12.)).text_color(rgb(MUTED)).child(
                    at.with_timezone(&chrono::Local)
                        .format("%b %-d, %Y · %-I:%M %p")
                        .to_string(),
                )
            });
        if self.chat_archived(chat) || !self.rewriting.sources.contains_key(&message) {
            return div().children(time).into_any_element();
        }
        let pending = self.rewriting.pending.contains(&message);
        let variant = self.rewriting.variants.get(&message);
        let label = if pending {
            "Shortening…"
        } else if variant.is_some_and(|v| v.showing) {
            "Original"
        } else if variant.is_some() {
            "Shortened version ready"
        } else if self.rewriting.errors.contains_key(&message) {
            "Retry shortening"
        } else {
            "Shorten"
        };
        let mut controls = row().flex_wrap().gap_2().child(
            compact_button(element_id("shorten-response", message), label)
                .text_size(px(12.))
                .text_color(rgb(MUTED))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if pending {
                        return;
                    }
                    if let Some(variant) = this.rewriting.variants.get_mut(&message) {
                        variant.showing = !variant.showing;
                        this.remeasure_message(chat, message);
                        cx.notify();
                    } else if this.app_settings.rewrite_model.is_none() {
                        this.open_settings(window, cx);
                    } else {
                        this.request_shorten(chat, message, cx);
                    }
                })),
        );
        controls = controls.children(time);
        if let Some(error) = self.rewriting.errors.get(&message) {
            controls = controls.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(MUTED))
                    .child(error.clone()),
            );
        }
        controls.into_any_element()
    }
}

#[cfg(test)]
#[gpui::test]
fn closing_a_chat_releases_layouts_and_ignores_late_shortening_errors(
    cx: &mut gpui::TestAppContext,
) {
    let mut harness = super::run_blocks::tests::Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("Answer", cx);
    view.update(cx, |v, cx| {
        let message = v.states[&chat].messages.last().unwrap().id;
        v.rewriting.sources.insert(message, "Answer".into());
        v.rewriting.pending.insert(message);
        assert!(
            !v.states[&chat]
                .selection
                .borrow()
                .painted_bounds()
                .is_empty()
        );
        v.close_tab(chat, cx);
        assert!(
            v.states[&chat]
                .selection
                .borrow()
                .painted_bounds()
                .is_empty()
        );
        v.rewrite_result(chat, message, Err("Provider failed".into()), cx);
        assert!(!v.rewriting.pending.contains(&message));
        assert!(!v.rewriting.errors.contains_key(&message));
    });
}
