use super::*;
use std::ops::Range;

#[derive(Default)]
pub(super) struct SkillUi {
    context: Option<(Uuid, Provider, PathBuf, u64)>,
    pub generation: u64,
    pending_send: Option<(Uuid, Draft)>,
    loading: bool,
    result: Option<Result<Vec<SkillDescriptor>, String>>,
    pub query: String,
    pub range: Option<Range<usize>>,
    pub automatic: bool,
    pub preview: Option<String>,
}

impl ChatsView {
    pub(super) fn edit_queued_message(&mut self, chat: Uuid, entry: Uuid, cx: &mut Context<Self>) {
        let Some(state) = self.states.get_mut(&chat) else {
            return;
        };
        if state.queue_edit_pending
            || state.enqueue_pending
            || state.importing
            || !state.panel_context.is_empty()
            || !state.attachments.is_empty()
            || !state.composer.read(cx).text().is_empty()
        {
            state.error =
                Some("Save or clear the current draft before editing a queued message.".into());
            cx.notify();
            return;
        }
        self.draft_changed(chat, cx);
        let state = self.states.get_mut(&chat).unwrap();
        state.queue_edit_pending = true;
        state.composer.update(cx, |e, cx| e.set_editable(false, cx));
        if self.persist.send(Persist::EditQueue(chat, entry)).is_err() {
            let state = self.states.get_mut(&chat).unwrap();
            state.queue_edit_pending = false;
            state.composer.update(cx, |e, cx| e.set_editable(true, cx));
            state.error = Some("The queue is unavailable. The message remains queued.".into());
        }
        cx.notify();
    }
    pub(super) fn skill_catalog_changed(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if self.skill_ui.context.as_ref().is_some_and(|c| c.0 == id) {
            self.skill_ui.generation += 1;
            self.skill_ui.loading = false;
            self.skill_ui.result = None;
            if self.active() == Some(id) && matches!(self.popup, Some(Popup::Skills)) {
                self.refresh_skills(id, true, cx);
            }
        }
    }
    fn skill_context(&self, id: Uuid) -> Result<(Uuid, Provider, PathBuf, u64), String> {
        let state = self.states.get(&id).ok_or("Conversation is unavailable")?;
        let workspace = effective_workspace(
            &self.services.launch_folder,
            &state.preferences,
            &self.projects,
        )
        .map_err(|e| e.to_string())?;
        let provider = state.preferences.execution.provider;
        Ok((
            id,
            provider,
            workspace,
            self.services.skills.revision(provider),
        ))
    }
    pub(super) fn skill_catalog_checked(&self) -> bool {
        self.active()
            .and_then(|id| self.skill_context(id).ok())
            .as_ref()
            == self.skill_ui.context.as_ref()
            && matches!(self.skill_ui.result, Some(Ok(_)))
    }
    pub(super) fn skill_entries(&self) -> &[SkillDescriptor] {
        if self
            .active()
            .and_then(|id| self.skill_context(id).ok())
            .as_ref()
            != self.skill_ui.context.as_ref()
        {
            return &[];
        }
        self.skill_ui
            .result
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
    pub(super) fn refresh_skills(&mut self, id: Uuid, refresh: bool, cx: &mut Context<Self>) {
        let context = match self.skill_context(id) {
            Ok(c) => c,
            Err(e) => {
                if let Some(state) = self.states.get_mut(&id) {
                    state.error = Some(e.clone());
                }
                self.skill_ui.pending_send = None;
                self.skill_ui.result = Some(Err(e));
                cx.notify();
                return;
            }
        };
        if self.skill_ui.context.as_ref() == Some(&context) && self.skill_ui.loading {
            return;
        }
        self.skill_ui.generation += 1;
        let generation = self.skill_ui.generation;
        self.skill_ui.context = Some(context.clone());
        self.skill_ui.loading = true;
        self.skill_ui.result = None;
        let service = self.services.skills.clone();
        let sender = self.sender.clone();
        self.services.runtime.spawn(async move {
            let result = service
                .list(context.1, &context.2, refresh)
                .await
                .map_err(|e| e.to_string());
            let _ = sender.send(UiEvent::Skills(generation, context, result));
        });
        cx.notify();
    }
    pub(super) fn skills_loaded(
        &mut self,
        generation: u64,
        context: (Uuid, Provider, PathBuf, u64),
        result: Result<Vec<SkillDescriptor>, String>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.skill_ui.generation
            || self.skill_context(context.0).ok().as_ref() != Some(&context)
        {
            return;
        }
        let pending_send = self.skill_ui.pending_send.take().filter(|(id, draft)| {
            self.states
                .get(id)
                .is_some_and(|s| s.composer.read(cx).draft(s.attachments.clone()) == *draft)
        });
        self.skill_ui.loading = false;
        self.skill_ui.result = Some(result);
        let entries = self.skill_entries();
        if let Some(state) = self.states.get(&context.0) {
            let changed = state
                .composer
                .update(cx, |editor, cx| editor.resolve_known_skills(entries, cx));
            if changed {
                self.draft_changed(context.0, cx);
            }
        }
        if let Some((id, _)) = pending_send {
            if let Some(Err(error)) = &self.skill_ui.result {
                self.states.get_mut(&id).unwrap().error = Some(error.clone());
            } else {
                self.send(id, cx);
            }
        }
        cx.notify();
    }
    pub(super) fn prepare_skill_send(&mut self, id: Uuid, cx: &mut Context<Self>) -> bool {
        let editor = self.states[&id].composer.read(cx);
        if !editor.skills().is_empty() {
            let invalid = match self.skill_context(id) {
                Ok((_, provider, workspace, _)) => editor.skills().iter().any(|m| {
                    m.reference.provider != provider
                        || m.reference.workspace != workspace
                        || !m.matches(editor.text())
                        || !m.is_prose(editor.text())
                }),
                Err(_) => true,
            };
            if invalid {
                self.states.get_mut(&id).unwrap().error =
                    Some("Replace or remove the unresolved skill before sending.".into());
                cx.notify();
                return false;
            }
        }
        if skill_tokens(editor.text()).is_empty()
            && !editor.text().contains("[$")
            && editor.skills().is_empty()
        {
            return true;
        }
        if self.skill_ui.context.as_ref() != self.skill_context(id).ok().as_ref()
            || self.skill_ui.result.is_none()
        {
            let draft = editor.draft(self.states[&id].attachments.clone());
            self.skill_ui.pending_send = Some((id, draft));
            self.refresh_skills(id, false, cx);
            return false;
        }
        let entries = self.skill_entries();
        if self.skill_catalog_checked()
            && editor.skills().iter().any(|m| {
                !entries
                    .iter()
                    .any(|e| e.reference == m.reference && e.unavailable.is_none())
            })
        {
            self.states.get_mut(&id).unwrap().error=Some("A selected skill is unavailable. Refresh Skills, or replace or remove its mention.".into());
            cx.notify();
            return false;
        }
        self.states[&id].composer.update(cx, |e, cx| {
            e.resolve_known_skills(entries, cx);
        });
        let editor = self.states[&id].composer.read(cx);
        for (range, name) in skill_tokens(editor.text()) {
            if editor.skills().iter().any(|m| m.range == range) {
                continue;
            }
            match resolve_skill_name(entries, &name) {
                SkillNameResolution::Ambiguous => {
                    self.states.get_mut(&id).unwrap().error = Some(format!(
                        "${name} has multiple sources. Choose its source in Skills."
                    ));
                    self.skill_ui.range = Some(range);
                    self.skill_ui.query = name;
                    self.skill_ui.automatic = true;
                    self.popup = Some(Popup::Skills);
                    cx.notify();
                    return false;
                }
                SkillNameResolution::Unavailable(reason) => {
                    self.states.get_mut(&id).unwrap().error = Some(format!(
                        "${name}: {reason}. Remove or replace this mention."
                    ));
                    cx.notify();
                    return false;
                }
                _ => {}
            }
        }
        true
    }
    pub(super) fn composer_skills_changed(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if self.update_command_picker(id, cx) {
            return;
        }
        let Some(state) = self.states.get(&id) else {
            return;
        };
        let query = state.composer.read(cx).skill_query();
        let entries = self.skill_entries();
        state.composer.update(cx, |editor, cx| {
            editor.resolve_known_skills(entries, cx);
        });
        if let Some((range, query)) = query {
            if self.active() == Some(id) && matches!(self.popup, None | Some(Popup::Skills)) {
                self.skill_ui.range = Some(range);
                self.skill_ui.query = query;
                self.skill_ui.automatic = true;
                let opening = !matches!(self.popup, Some(Popup::Skills));
                self.popup = Some(Popup::Skills);
                self.popup_index = 0;
                self.popup_scroll.set_offset(gpui::point(px(0.), px(0.)));
                if opening
                    || self.skill_ui.context.as_ref() != self.skill_context(id).ok().as_ref()
                    || self.skill_ui.result.is_none()
                {
                    self.refresh_skills(id, false, cx);
                }
            }
        } else if self.skill_ui.automatic && matches!(self.popup, Some(Popup::Skills)) {
            self.popup = None;
        }
        let text = self.states[&id].composer.read(cx).text();
        if (!skill_tokens(text).is_empty() || text.contains("[$"))
            && self.skill_ui.context.as_ref() != self.skill_context(id).ok().as_ref()
        {
            self.refresh_skills(id, false, cx);
        }
        self.draft_changed(id, cx);
    }
    pub(super) fn open_skills(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.active() else {
            return;
        };
        self.skill_ui.automatic = false;
        self.skill_ui.query.clear();
        self.skill_ui.range = self.states[&id]
            .composer
            .read(cx)
            .skill_query()
            .map(|(r, _)| r);
        self.refresh_skills(id, false, cx);
        self.open_picker(Popup::Skills, window, cx);
    }
    pub(super) fn skill_choices(&self) -> Vec<PickerChoice> {
        let query = self.skill_ui.query.to_lowercase();
        self.skill_entries()
            .iter()
            .filter(|d| {
                d.unavailable.is_none()
                    && (d.reference.name.to_lowercase().contains(&query)
                        || d.description.to_lowercase().contains(&query))
            })
            .take(10)
            .map(|d| PickerChoice {
                label: format!("{} · {}\n{}", d.reference.name, d.source, d.description),
                selected: false,
                action: PickerAction::Skill(d.reference.clone()),
            })
            .collect()
    }
    pub(super) fn select_skill(
        &mut self,
        reference: SkillReference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.active() else {
            return;
        };
        if self.skill_context(id).ok().as_ref().map(|c| (c.1, &c.2))
            != Some((reference.provider, &reference.workspace))
        {
            return;
        }
        let composer = self.states[&id].composer.clone();
        let range = self
            .skill_ui
            .range
            .take()
            .unwrap_or_else(|| composer.read(cx).selection());
        if let Some(limit) = reference.provider.explicit_skill_limit()
            && composer
                .read(cx)
                .skills()
                .iter()
                .filter(|m| m.reference != reference && m.range != range)
                .map(|m| &m.reference.path)
                .collect::<std::collections::HashSet<_>>()
                .len()
                >= limit
            && let Some(message) = reference.provider.skill_limit_message()
        {
            self.states.get_mut(&id).unwrap().error =
                Some(format!("{message}. Remove the current mention first."));
            return;
        }
        self.dismiss_popup(window, cx);
        composer.update(cx, |editor, cx| editor.select_skill(range, reference, cx));
    }
    pub(super) fn inspect_skill(&mut self, reference: SkillReference, cx: &mut Context<Self>) {
        self.skill_ui.preview = Some(format!(
            "{}\n\nLoading instructions…",
            reference.path.display()
        ));
        self.popup = Some(Popup::SkillDetails);
        self.skill_ui.generation += 1;
        let generation = self.skill_ui.generation;
        let service = self.services.skills.clone();
        let sender = self.sender.clone();
        self.services.runtime.spawn(async move {
            let result = service
                .inspect(&reference)
                .await
                .map(|text| format!("{}\n\n{text}", reference.path.display()))
                .unwrap_or_else(|e| e.to_string());
            let _ = sender.send(UiEvent::SkillPreview(generation, result));
        });
        cx.notify();
    }
    pub(super) fn render_skills(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut panel = div().flex().flex_col().min_h(px(0.)).gap_1();
        if !self.skill_ui.automatic {
            panel = panel.child(self.model_search.clone());
        }
        panel = panel.child(
            row()
                .child(muted(
                    match self
                        .skill_ui
                        .context
                        .as_ref()
                        .and_then(|c| c.1.explicit_skill_limit())
                    {
                        Some(1) => "Skills · one per message".to_owned(),
                        Some(limit) => format!("Skills · {limit} per message"),
                        None => "Skills".to_owned(),
                    },
                ))
                .child(div().flex_1())
                .child(
                    compact_button("refresh-skills", "Refresh").on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Some(id) = this.active() {
                                this.refresh_skills(id, true, cx);
                            }
                        },
                    )),
                ),
        );
        if self.skill_ui.loading {
            panel = panel.child(muted("Loading skills…"));
        }
        if let Some(Err(error)) = &self.skill_ui.result {
            panel = panel.child(div().text_xs().text_color(rgb(DANGER)).child(error.clone()));
        }
        let choices = self.skill_choices();
        if choices.is_empty()
            && !self.skill_ui.loading
            && matches!(self.skill_ui.result, Some(Ok(_)))
        {
            panel = panel.child(muted(
                match resolve_skill_name(self.skill_entries(), &self.skill_ui.query) {
                    SkillNameResolution::Unavailable(reason) => reason,
                    _ => "No matching skills".into(),
                },
            ));
        }
        // The rows scroll on their own so keyboard selection can reveal them.
        let mut items = div()
            .id("skill-choices")
            .overflow_y_scroll()
            .track_scroll(&self.popup_scroll)
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap_1();
        for (index, choice) in choices.into_iter().enumerate() {
            let PickerAction::Skill(reference) = choice.action else {
                continue;
            };
            let inspect = reference.clone();
            let path = reference.path.display().to_string();
            items = items.child(
                row()
                    .flex_shrink_0()
                    .gap_1()
                    .child(
                        compact_button(element_id("skill-choice", index), choice.label)
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(12.))
                            .bg(rgb(if index == self.popup_index {
                                PANEL_HOVER
                            } else {
                                MENU
                            }))
                            .tooltip(hint(path))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_skill(reference.clone(), window, cx)
                            })),
                    )
                    .child(
                        compact_button(element_id("inspect-skill", index), "Inspect")
                            .text_xs()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.inspect_skill(inspect.clone(), cx)
                            })),
                    ),
            );
        }
        panel.child(items).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::run_blocks::tests::Harness;
    use gpui::{Entity, VisualTestContext};

    /// Stand in for the provider's catalog; a later real reply is stale and ignored.
    fn load_catalog(view: &Entity<ChatsView>, cx: &mut VisualTestContext, id: Uuid) {
        view.update(cx, |v, cx| {
            let context = v.skill_context(id).unwrap();
            let entries = (0..10)
                .map(|index| SkillDescriptor {
                    reference: SkillReference {
                        provider: context.1,
                        name: format!("ski-{index}"),
                        path: context.2.join(format!("ski-{index}/SKILL.md")),
                        workspace: context.2.clone(),
                    },
                    description: "A skill".into(),
                    source: "Project".into(),
                    command: format!("ski-{index}"),
                    unavailable: None,
                })
                .collect();
            v.skill_ui.context = Some(context.clone());
            v.skills_loaded(v.skill_ui.generation, context, Ok(entries), cx);
            v.skill_ui.generation += 1;
        });
        cx.run_until_parked();
    }

    fn composer_state(
        view: &Entity<ChatsView>,
        cx: &mut VisualTestContext,
        id: Uuid,
    ) -> (String, Range<usize>) {
        view.read_with(cx, |v, cx| {
            let composer = v.states[&id].composer.read(cx);
            (composer.content(), composer.selection())
        })
    }

    fn assert_selected(view: &Entity<ChatsView>, cx: &mut VisualTestContext, index: usize) {
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert_eq!(v.popup_index, index);
            let visible = v.popup_scroll.bounds();
            let row = v.popup_scroll.bounds_for_item(index).expect("tracked row");
            let top = row.top() + v.popup_scroll.offset().y;
            assert!(
                top >= visible.top() - px(1.) && top + row.size.height <= visible.bottom() + px(1.),
                "row {index} is outside the visible list"
            );
        });
    }

    fn focused_composer<'a>(
        harness: &mut Harness,
        cx: &'a mut gpui::TestAppContext,
    ) -> (Entity<ChatsView>, &'a mut VisualTestContext) {
        let (view, cx) = harness.open("Answer", cx);
        let id = harness.chat;
        view.update_in(cx, |v, window, cx| {
            v.states[&id].composer.focus_handle(cx).focus(window, cx)
        });
        cx.run_until_parked();
        (view, cx)
    }

    #[gpui::test]
    fn typed_skill_picker_is_navigated_from_the_focused_composer(cx: &mut gpui::TestAppContext) {
        let mut harness = Harness::new();
        let (view, cx) = focused_composer(&mut harness, cx);
        let id = harness.chat;
        cx.simulate_input("first\n$ski");
        load_catalog(&view, cx, id);
        let typed = composer_state(&view, cx, id);
        assert_selected(&view, cx, 0);

        for index in 1..10 {
            cx.simulate_keystrokes("down");
            assert_selected(&view, cx, index);
        }
        // The list is longer than the picker, so revealing the last row scrolled it.
        view.read_with(cx, |v, _| assert!(v.popup_scroll.offset().y < px(0.)));
        cx.simulate_keystrokes("down");
        assert_selected(&view, cx, 0);
        cx.simulate_keystrokes("up");
        assert_selected(&view, cx, 9);
        cx.simulate_keystrokes("up");
        assert_selected(&view, cx, 8);
        cx.simulate_keystrokes("tab");
        assert_selected(&view, cx, 9);
        cx.simulate_keystrokes("shift-tab");
        assert_selected(&view, cx, 8);
        // Navigation leaves the draft and caret where they were.
        assert_eq!(composer_state(&view, cx, id), typed);

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        view.read_with(cx, |v, cx| {
            let composer = v.states[&id].composer.read(cx);
            assert!(v.popup.is_none());
            assert_eq!(composer.content(), "first\n$ski-8");
            assert_eq!(composer.skills().len(), 1);
            assert_eq!(composer.skills()[0].reference.name, "ski-8");
        });
        assert!(harness.sent().is_empty());

        // With the picker closed, arrows move the caret again.
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        assert!(composer_state(&view, cx, id).1.end <= "first".len());
    }

    #[gpui::test]
    fn escape_modifiers_and_the_mouse_keep_their_behaviour(cx: &mut gpui::TestAppContext) {
        let mut harness = Harness::new();
        let (view, cx) = focused_composer(&mut harness, cx);
        let id = harness.chat;
        cx.simulate_input("first\n$ski");
        load_catalog(&view, cx, id);
        let end = composer_state(&view, cx, id).1.end;

        // A modified arrow still selects text rather than moving the picker.
        cx.simulate_keystrokes("shift-up");
        cx.run_until_parked();
        let selection = composer_state(&view, cx, id).1;
        assert!(selection.start < "first".len() + 1 && selection.end == end);
        view.read_with(cx, |v, _| assert_eq!(v.popup_index, 0));
        cx.simulate_keystrokes("right");

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        view.read_with(cx, |v, _| assert!(v.popup.is_none()));
        assert_eq!(composer_state(&view, cx, id).0, "first\n$ski");
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        assert!(composer_state(&view, cx, id).1.end <= "first".len());

        cx.simulate_keystrokes("down");
        cx.simulate_input("l");
        load_catalog(&view, cx, id);
        cx.simulate_keystrokes("backspace");
        cx.run_until_parked();
        let row = view.read_with(cx, |v, _| {
            let mut row = v.popup_scroll.bounds_for_item(1).expect("second row");
            row.origin.y += v.popup_scroll.offset().y;
            row
        });
        cx.simulate_click(
            gpui::point(row.left() + px(20.), row.center().y),
            Default::default(),
        );
        cx.run_until_parked();
        assert_eq!(composer_state(&view, cx, id).0, "first\n$ski-1");
        assert!(harness.sent().is_empty());
    }

    #[gpui::test]
    fn command_picker_arrows_work_from_the_focused_composer(cx: &mut gpui::TestAppContext) {
        let mut harness = Harness::new();
        let (view, cx) = focused_composer(&mut harness, cx);
        cx.simulate_input("/extension ");
        cx.run_until_parked();
        cx.simulate_keystrokes("down down up");
        view.read_with(cx, |v, _| {
            assert!(matches!(v.popup, Some(Popup::Commands)));
            assert_eq!(v.popup_index, 1);
        });
    }

    #[gpui::test]
    fn manual_picker_and_empty_results_handle_arrows(cx: &mut gpui::TestAppContext) {
        let mut harness = Harness::new();
        let (view, cx) = focused_composer(&mut harness, cx);
        let id = harness.chat;

        // With no match there is nothing to choose, so the caret still moves.
        cx.simulate_input("first\n$zzz");
        load_catalog(&view, cx, id);
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        assert!(composer_state(&view, cx, id).1.end <= "first".len());

        view.update_in(cx, |v, window, cx| v.open_skills(window, cx));
        load_catalog(&view, cx, id);
        cx.simulate_keystrokes("down down up");
        assert_selected(&view, cx, 1);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(composer_state(&view, cx, id).0.contains("$ski-1"));
        assert!(harness.sent().is_empty());
    }
}
