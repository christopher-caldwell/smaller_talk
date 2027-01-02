use super::*;

mod questions;

fn send_button(id: &'static str, can_send: bool, queued_action: bool) -> gpui::Stateful<gpui::Div> {
    compact_button_with_hover(id, "", if can_send { ACCENT } else { PANEL_HOVER })
        .debug_selector(|| id.into())
        .aria_label(if queued_action {
            "Queue message"
        } else {
            "Send message"
        })
        .focus(move |s| {
            s.border_color(rgb(FOCUS))
                .bg(rgb(if can_send { ACCENT } else { PANEL_HOVER }))
        })
        .tab_stop(can_send)
        .flex_shrink_0()
        .size(px(30.))
        .px_0()
        .py_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(rgb(if can_send { SEND } else { PANEL_HOVER }))
        .text_color(rgb(if can_send { PANEL } else { MUTED }))
        .child(
            icon(if queued_action { "queue" } else { "arrow-up" })
                .size(px(16.))
                .text_color(rgb(if can_send { PANEL } else { MUTED })),
        )
}

impl ChatsView {
    pub(super) fn render_composer(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let state = &self.states[&id];
        let mut composer = div()
            .id("chat-composer")
            .debug_selector(|| "assistant-composer".into())
            .w_full()
            .max_w(px(800.))
            .min_w(px(0.))
            .px_3()
            .py(px(10.))
            .rounded_xl()
            .border_1()
            .border_color(if state.composer.focus_handle(cx).is_focused(window) {
                gpui::rgba((FOCUS << 8) | 0x88)
            } else {
                quiet_border()
            })
            .bg(rgb(COMPOSER))
            .flex()
            .flex_col()
            .gap(px(6.));
        let settings = state.preferences.execution.clone();
        let working = state.activity.is_some();
        let settings_locked =
            working || state.settings_pending || state.enqueue_pending || state.queue_edit_pending;
        // Use the measured conversation width; leave room for the fixed controls.
        let model_width = (state.width - px(240.)).clamp(px(48.), px(210.));
        let model = self
            .selected_model(id)
            .map(|m| m.label.clone())
            .unwrap_or_else(|| {
                settings.model.clone().unwrap_or_else(|| {
                    match self.catalogs.get(&settings.provider) {
                        None => "Loading models…".into(),
                        Some(Err(_)) => "Models unavailable".into(),
                        Some(Ok(_)) => "Choose model".into(),
                    }
                })
            });
        let model_hint = format!("{} · {}", settings.provider.label(), model);
        let effort = settings
            .effort
            .as_deref()
            .map(effort_label)
            .unwrap_or_else(|| {
                self.selected_model(id)
                    .and_then(|m| m.default_effort.as_deref())
                    .map(effort_label)
                    .unwrap_or_else(|| "Default".into())
            });
        let answering = state.pending.as_ref().is_some_and(|p| p.request.deferred);
        let usage_command =
            composer_command(state.composer.read(cx).text()) == ComposerCommand::Usage;
        let queued_action = !usage_command
            && !answering
            && (working
                || self
                    .queues
                    .get(&id)
                    .is_some_and(|q| q.paused.is_some() || !q.entries.is_empty()));
        let provider_enabled = self.app_settings.provider(settings.provider).enabled;
        let provider_ready = matches!(
            self.provider_status.get(&settings.provider),
            Some(ProviderReadiness::Ready)
        );
        let model_available = self.selected_model(id).is_some();
        let current_workspace = effective_workspace(
            &self.services.launch_folder,
            &state.preferences,
            &self.projects,
        )
        .ok();
        let entries = self.skill_entries();
        let selected_skills_valid = state.composer.read(cx).skills().iter().all(|m| {
            m.reference.provider == settings.provider
                && current_workspace.as_ref() == Some(&m.reference.workspace)
                && (!self.skill_catalog_checked()
                    || entries
                        .iter()
                        .any(|e| e.reference == m.reference && e.unavailable.is_none()))
        });
        let can_send = (usage_command
            || selected_skills_valid && provider_ready && model_available)
            && state.loaded
            && provider_enabled
            && !self.global_settings_save.is_saving()
            && !self.command_pending.contains(&id)
            && !self.navigation_pending.contains(&id)
            && !state.enqueue_pending
            && !state.queue_edit_pending
            && !state.importing
            && !state.settings_pending
            && !state.settings_error
            && !(self.browser.saving() && !state.annotations.is_empty())
            && (!state.composer.read(cx).text().trim().is_empty()
                || !state.panel_context.is_empty()
                || !state.attachments.is_empty()
                || !state.annotations.is_empty());
        let send = send_button("send-message", can_send, queued_action)
            .tooltip(hint(if !usage_command && !selected_skills_valid {
                "Replace or remove unresolved skills before sending"
            } else if !provider_enabled {
                "Enable this provider in Settings or choose another model"
            } else if !usage_command && !provider_ready {
                "Check provider installation and sign-in in Settings, then Refresh"
            } else if !usage_command && !model_available {
                "Choose an available model before sending"
            } else if self.global_settings_save.is_saving() {
                "Saving global settings…"
            } else if state.enqueue_pending {
                "Saving message…"
            } else if state.importing {
                "Wait for attachments to finish saving"
            } else if state.settings_pending {
                "Saving chat settings…"
            } else if state.settings_error {
                "Resolve the settings error before sending"
            } else if usage_command {
                "Show provider usage"
            } else if queued_action {
                "Queue message"
            } else {
                "Send message (Enter or Cmd+Enter)"
            }))
            .when(can_send, |button| {
                button.on_click(cx.listener(move |this, _, _, cx| this.send(id, cx)))
            });
        composer = composer
            .on_drop(cx.listener(move |this, files: &ExternalPaths, _, cx| {
                this.import_files(id, files.paths().to_vec(), cx)
            }))
            .drag_over::<ExternalPaths>(|style, _, _, _| {
                style.border_color(rgb(FOCUS)).bg(rgb(PANEL_HOVER))
            });
        if let Some(annotations) = self.render_annotations(id, cx) {
            composer = composer.child(annotations);
        }
        if !state.panel_context.is_empty() {
            let mut number = 0;
            // Pills size to their text and wrap; many of them scroll in a few rows.
            let mut chips = div()
                .flex()
                .flex_wrap()
                .items_start()
                .id("panel-context")
                .debug_selector(|| "context-pills".into())
                .max_h(px(118.))
                .overflow_y_scroll()
                .gap_1()
                .flex_shrink_0();
            for item in &state.panel_context {
                let key = item.id.clone();
                let remove = key.clone();
                let model_note = model_notes::note(item);
                let marker = model_note.as_ref().and_then(|n| n.marker()).map(|k| {
                    number += 1;
                    (k.to_owned(), number)
                });
                let is_note = marker.is_some();
                let label = model_note
                    .as_ref()
                    .map(|n| n.target())
                    .unwrap_or_else(|| format!("{} · {}", item.source, item.title));
                // Spoken and hovered text carries what the pill leaves out.
                let spoken = match &marker {
                    Some((_, n)) => format!("annotation {n}, {label}"),
                    None => label.clone(),
                };
                let comment = model_note
                    .as_ref()
                    .map(|n| n.comment.trim().replace("\\$", "$"))
                    .filter(|c| !c.is_empty());
                let hover = match &comment {
                    Some(c) if c.chars().count() > 400 => {
                        format!("{}…", c.chars().take(400).collect::<String>())
                    }
                    Some(c) => c.clone(),
                    None if is_note => "Show on model".into(),
                    None => format!("{label} · Click to inspect"),
                };
                let edit_label = spoken.clone();
                let remove_label = spoken.clone();
                let model_context = model_note.is_some() && !is_note;
                let edit_key = key.clone();
                let expanded = self.panel.expanded.as_ref() == Some(&key);
                chips = chips.child(
                    row()
                        .id(element_id("context-pill", &key))
                        .debug_selector({
                            let key = key.clone();
                            move || format!("context-pill-{key}")
                        })
                        .flex_shrink_0()
                        .max_w_full()
                        .rounded_full()
                        .border_1()
                        .border_color(if expanded {
                            gpui::rgb(FOCUS)
                        } else {
                            quiet_border()
                        })
                        .bg(rgb(PANEL_HOVER))
                        .pl(px(if is_note { 3. } else { 9. }))
                        .pr(px(3.))
                        .py(px(1.))
                        .gap(px(3.))
                        .when_some(marker.as_ref(), |row, (snapshot, n)| {
                            row.child(
                                div()
                                    .id(element_id("marker", &key))
                                    .cursor_pointer()
                                    .on_click(cx.listener({
                                        let snapshot = snapshot.clone();
                                        let number = *n;
                                        move |this, _, window, cx| {
                                            this.review_model_note(
                                                id,
                                                snapshot.clone(),
                                                number,
                                                window,
                                                cx,
                                            )
                                        }
                                    }))
                                    .flex_shrink_0()
                                    .size(px(19.))
                                    .rounded_full()
                                    .bg(rgb(ACCENT))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .text_color(rgb(SELECTED_INK))
                                    .child(n.to_string()),
                            )
                        })
                        .child(
                            div()
                                .id(element_id("inspect-context", &key))
                                .role(gpui::Role::Button)
                                .tab_index(0)
                                .aria_label(match &comment {
                                    Some(c) => format!("Review {spoken}: {c}"),
                                    None => format!("Review {spoken}"),
                                })
                                .focus(|s| s.text_color(rgb(ACCENT)))
                                .min_w(px(0.))
                                .max_w(px(180.))
                                .truncate()
                                .cursor_pointer()
                                .text_xs()
                                .tooltip(hint(hover))
                                .child(label)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if this.panel.edit.is_some() {
                                        this.finish_model_note(true, cx);
                                        if this.panel.edit.is_some() {
                                            return;
                                        }
                                    }
                                    if let Some((ref snapshot, n)) = marker {
                                        this.review_model_note(id, snapshot.clone(), n, window, cx);
                                    } else if model_context {
                                        return;
                                    }
                                    this.panel.expanded = (!expanded).then(|| key.clone());
                                    cx.notify();
                                })),
                        )
                        .when(is_note, |chip| {
                            chip.child(
                                icon_button(element_id("edit-context", &edit_key), "pencil")
                                    .aria_label(format!("Edit {edit_label}"))
                                    .tooltip(hint("Edit annotation"))
                                    .size(px(20.))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if this.panel.edit.is_some() {
                                            this.finish_model_note(true, cx);
                                        }
                                        this.edit_model_note(id, edit_key.clone(), window, cx);
                                    })),
                            )
                        })
                        .child(
                            icon_button(element_id("remove-context", &remove), "close")
                                .debug_selector({
                                    let remove = remove.clone();
                                    move || format!("remove-context-{remove}")
                                })
                                .aria_label(format!("Remove {remove_label}"))
                                .tooltip(hint(if is_note {
                                    "Remove annotation"
                                } else {
                                    "Remove context"
                                }))
                                .size(px(20.))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(state) = this.states.get_mut(&id) {
                                        state.panel_context.retain(|a| a.id != remove);
                                        if this.panel.edit.as_ref().is_some_and(|e| e.key == remove)
                                        {
                                            this.panel.edit = None;
                                        }
                                        if this.panel.expanded.as_ref() == Some(&remove) {
                                            this.panel.expanded = None;
                                        }
                                    }
                                    this.draft_changed(id, cx);
                                })),
                        ),
                );
            }
            composer = composer.child(chips);
            if let Some(item) = state
                .panel_context
                .iter()
                .find(|item| Some(&item.id) == self.panel.expanded.as_ref())
            {
                let mut card = div()
                    .id(element_id("context-preview", &item.id))
                    .p_2()
                    .rounded_md()
                    .bg(rgb(PANEL_HOVER));
                if let Some(n) = model_notes::note(item) {
                    let mut bar = row()
                        .justify_between()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(n.target());
                    if let Some(edit) = self.panel.edit.as_ref().filter(|edit| edit.key == item.id)
                    {
                        bar = bar.child(
                            row()
                                .gap_1()
                                .child(compact_button("cancel-model-note", "Cancel").on_click(
                                    cx.listener(|this, _, _, cx| this.finish_model_note(false, cx)),
                                ))
                                .child(
                                    compact_button("save-model-note", "Save")
                                        .text_color(rgb(ACCENT))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.finish_model_note(true, cx)
                                        })),
                                ),
                        );
                        card = card.flex().flex_col().gap_1().child(bar).child(
                            div()
                                .rounded_md()
                                .p_2()
                                .bg(rgb(COMPOSER))
                                .border_1()
                                .border_color(rgb(FOCUS))
                                .child(edit.editor.clone()),
                        );
                        if let Some(error) = &edit.error {
                            card = card.child(div().text_xs().child(error.clone()));
                        }
                    } else {
                        card = card
                            .max_h(px(160.))
                            .overflow_y_scroll()
                            .child(bar)
                            .child(div().text_size(px(14.)).child(n.comment.to_owned()));
                    }
                } else {
                    card = card
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .text_xs()
                        .child(item.text.clone());
                }
                composer = composer.child(card);
            }
        }
        if !state.attachments.is_empty() {
            let mut files = row()
                .id("draft-attachments")
                .overflow_x_scroll()
                .flex_shrink_0()
                .gap_2()
                .py_1();
            for file in &state.attachments {
                let file_id = file.id.clone();
                files = files.child(
                    row()
                        .flex_shrink_0()
                        .rounded_md()
                        .bg(rgb(PANEL_HOVER))
                        .px_2()
                        .py_1()
                        .max_w(px(240.))
                        .when_some(file.preview_path.clone(), |row, path| {
                            row.child(thumbnail(
                                element_id("draft-image-cache", &file.id),
                                path,
                                48.,
                                40.,
                            ))
                        })
                        .child(
                            div()
                                .id(element_id("attachment-name", &file.id))
                                .tooltip(hint(format!(
                                    "{} · {} KiB",
                                    file.name,
                                    file.byte_len.div_ceil(1024)
                                )))
                                .text_xs()
                                .truncate()
                                .child(file.name.clone()),
                        )
                        .child(
                            icon_button(element_id("remove-attachment", &file.id), "close")
                                .aria_label(format!("Remove {}", file.name))
                                .tooltip(hint(format!("Remove {}", file.name)))
                                .size(px(22.))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(state) = this.states.get_mut(&id) {
                                        state.attachments.retain(|a| a.id != file_id);
                                    }
                                    this.draft_changed(id, cx);
                                })),
                        ),
                );
            }
            composer = composer.child(files);
        }
        for mention in state.composer.read(cx).skills() {
            let unavailable = mention.reference.provider != settings.provider
                || current_workspace.as_ref() != Some(&mention.reference.workspace)
                || (self.skill_catalog_checked()
                    && !entries
                        .iter()
                        .any(|d| d.reference == mention.reference && d.unavailable.is_none()));
            if unavailable {
                let remove = mention.range.clone();
                let replace = mention.range.clone();
                composer = composer.child(
                    row()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(rgb(DANGER))
                                .child(format!(
                                    "${} needs a source for this provider and folder",
                                    mention.reference.name
                                )),
                        )
                        .child(
                            compact_button(
                                element_id("replace-skill", mention.range.start),
                                "Replace",
                            )
                            .text_xs()
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.open_skills(window, cx);
                                    this.skill_ui.range = Some(replace.clone());
                                },
                            )),
                        )
                        .child(
                            compact_button(
                                element_id("remove-skill", mention.range.start),
                                "Remove",
                            )
                            .text_xs()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(state) = this.states.get(&id) {
                                        state
                                            .composer
                                            .update(cx, |e, cx| e.remove_skill(remove.clone(), cx));
                                    }
                                },
                            )),
                        ),
                );
            }
        }
        if state.queue_edit_pending {
            composer = composer.child(muted("Restoring queued message…"));
        }
        if state.importing {
            composer = composer.child(muted("Saving attachments…"));
        }
        composer = composer.child(state.composer.clone());
        let attach = icon_button("attach-files", "plus")
            .aria_label("Attach files")
            .when(self.popup.is_none(), |b| {
                b.tooltip(hint("Attach files or choose skills"))
            })
            .flex_shrink_0()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_picker(Popup::Attachments, window, cx)
            }));
        let model = self
            .picker_control(
                Some(id),
                "model-picker",
                compact_button("model-picker", "")
                    .aria_label(format!("Model: {model}"))
                    .h(px(28.))
                    .py_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().min_w(px(0.)).truncate().child(model.clone()))
                    .child(icon("chevron-down").size(px(11.)).text_color(rgb(MUTED)))
                    .when(self.popup.is_none(), |b| {
                        b.tooltip(hint(if settings_locked {
                            "Model changes are available after the current operation finishes."
                                .into()
                        } else {
                            model_hint
                        }))
                    })
                    .opacity(if settings_locked { 0.5 } else { 1. })
                    .tab_stop(!settings_locked)
                    .min_w(px(0.))
                    .when(!settings_locked, |b| {
                        b.on_click(cx.listener(|this, _, window, cx| {
                            this.open_picker(Popup::Models, window, cx)
                        }))
                    }),
                cx,
            )
            .min_w(px(0.))
            .max_w(model_width);
        let effort = self
            .picker_control(
                Some(id),
                "effort-picker",
                compact_button("effort-picker", "")
                    .aria_label(format!("Effort: {effort}"))
                    .h(px(28.))
                    .py_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().min_w(px(0.)).truncate().child(effort))
                    .child(icon("chevron-down").size(px(11.)).text_color(rgb(MUTED)))
                    .when(self.popup.is_none(), |b| {
                        b.tooltip(hint(if settings_locked {
                            "Effort changes are available after the current operation finishes."
                        } else {
                            "Reasoning effort for the selected model"
                        }))
                    })
                    .opacity(if settings_locked { 0.5 } else { 1. })
                    .tab_stop(!settings_locked)
                    .text_color(rgb(MUTED))
                    .when(!settings_locked, |b| {
                        b.on_click(cx.listener(|this, _, window, cx| {
                            this.open_picker(Popup::Effort, window, cx)
                        }))
                    }),
                cx,
            )
            .min_w(px(0.))
            .flex_shrink_0()
            .max_w(px(105.));
        let mode = compact_button(
            "plan-mode",
            if settings.plan_mode { "Plan" } else { "Chat" },
        )
        .opacity(if settings_locked { 0.5 } else { 1. })
        .tooltip(hint(if settings_locked {
            "Mode changes are available after the current operation finishes."
        } else if settings.plan_mode {
            "Plan mode: discuss and propose a plan. Implementation requires your choice."
        } else {
            "Chat mode: switch to Plan to request a plan before implementation."
        }))
        .tab_stop(!settings_locked)
        .flex_shrink_0()
        .h(px(28.))
        .py_0()
        .flex()
        .items_center()
        .bg(rgb(if settings.plan_mode {
            PANEL_HOVER
        } else {
            COMPOSER
        }))
        .text_color(rgb(if settings.plan_mode { ACCENT } else { MUTED }))
        .when(!settings_locked, |b| {
            b.on_click(cx.listener(move |this, _, _, cx| {
                if let Some(state) = this.states.get(&id) {
                    let mut prefs = state.preferences.clone();
                    prefs.execution.plan_mode = !prefs.execution.plan_mode;
                    this.save_preferences(id, prefs, cx);
                }
            }))
        });
        let permission_mode = settings.permission_mode();
        let effective = state.effective_permissions;
        let permission_label = match effective {
            Some(effective)
                if permission_mode != PermissionMode::ProviderDefault
                    && effective != permission_mode
                    && !settings.plan_mode =>
            {
                format!("{} → {}", permission_mode.label(), effective.label())
            }
            _ => permission_mode.label().to_owned(),
        };
        let permission_detail = effective
            .map(|mode| {
                format!(
                    "\nProvider reports: {}. Account and organization policies still apply.",
                    mode.label()
                )
            })
            .unwrap_or_default();
        let permissions = self.picker_control(
            Some(id),
            "permissions-picker",
            compact_button("permissions-picker", "")
                .aria_label(format!("Permissions: {permission_label}"))
                .h(px(28.))
                .py_0()
                .flex()
                .items_center()
                .gap_1()
                .max_w(px(130.))
                .child(div().min_w(px(0.)).truncate().child(permission_label))
                .child(icon("chevron-down").size(px(11.)).text_color(rgb(MUTED)))
                .text_color(rgb(if permission_mode == PermissionMode::FullAccess {
                    ATTENTION
                } else {
                    MUTED
                }))
                .opacity(if settings_locked { 0.5 } else { 1. })
                .tab_stop(!settings_locked)
                .tooltip(hint(format!(
                    "{} permissions · This conversation\n{}\n{}{}",
                    settings.provider.label(),
                    permission_mode.description(),
                    if settings.plan_mode {
                        "Plan mode remains active."
                    } else if settings_locked {
                        "Change permissions after the current operation finishes."
                    } else {
                        "Saved locally, separately for each provider."
                    },
                    permission_detail
                )))
                .when(!settings_locked, |button| {
                    button.on_click(cx.listener(|this, _, window, cx| {
                        this.open_picker(Popup::Permissions, window, cx)
                    }))
                }),
            cx,
        );
        let selection = row()
            .gap_1()
            .min_w(px(0.))
            .max_w(px(310.))
            .child(model)
            .child(effort);
        let controls = row()
            .w_full()
            .items_end()
            .gap_1()
            .child(
                row()
                    .flex_1()
                    .min_w(px(0.))
                    .flex_wrap()
                    .gap_1()
                    .child(attach)
                    .when(settings.provider.supports_plan_mode(), |row| {
                        row.child(mode)
                    })
                    .child(selection)
                    .child(permissions),
            )
            .when_some(
                self.queues.get(&id).and_then(|queue| queue.active_entry),
                |controls, entry| {
                    controls.child(
                        compact_button("stop-response", "Stop")
                            .flex_shrink_0()
                            .tooltip(hint("Stop this response and pause any queued messages"))
                            .on_click(cx.listener(move |this, _, _, _| {
                                this.services.queue.stop(id, entry)
                            })),
                    )
                },
            )
            .child(send);
        let composer = composer.when_some(
            self.usage
                .summary(id, settings.provider, chrono::Utc::now().timestamp()),
            |composer, summary| {
                composer.child(
                    div()
                        .w_full()
                        .text_size(px(12.))
                        .text_color(rgb(MUTED))
                        .child(summary),
                )
            },
        );
        self.picker_control(Some(id), "skills-picker", composer.child(controls), cx)
            .w_full()
            .max_w(px(800.))
            .into_any_element()
    }
}

impl ChatsView {
    pub(super) fn render_queue(
        &self,
        chat: Uuid,
        height: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let queue = self.queues.get(&chat)?;
        if queue.entries.is_empty() && queue.paused.is_none() {
            return None;
        }
        // A deferred question does not hold the provider, so it does not block steering.
        let waiting = self
            .states
            .get(&chat)
            .and_then(|s| s.pending.as_ref())
            .is_some_and(|p| !p.request.deferred);
        let mut panel = div()
            .w_full()
            .max_w(px(800.))
            .min_w(px(0.))
            .rounded_lg()
            .bg(rgb(COMPOSER))
            .border_1()
            .border_color(quiet_border())
            .text_size(px(13.));
        if let Some(reason) = &queue.paused {
            panel = panel.child(
                row()
                    .px_2()
                    .py_1()
                    .child(
                        div()
                            .id("queue-pause-reason")
                            .flex_1()
                            .truncate()
                            .text_color(rgb(MUTED))
                            .tooltip(hint(reason.clone()))
                            .child(reason.clone()),
                    )
                    .child(
                        compact_button("resume-queue", "Resume")
                            .px_2()
                            .py_1()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.services.queue.resume(chat);
                                if let Some(state) = this.states.get(&chat) {
                                    state.composer.focus_handle(cx).focus(window, cx);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        let mut rows = div()
            .id("queued-messages")
            .max_h(px(if waiting && height < px(600.) {
                32.
            } else {
                96.
            }))
            .overflow_y_scroll();
        for entry in &queue.entries {
            let id = entry.id;
            let sending = matches!(entry.state.as_str(), "dispatching" | "steering");
            let uncertain = entry.state == "uncertain";
            let result = crate::run::parse_result(&entry.draft.text).map(|r| r.label());
            let text = match &result {
                Some(label) => label,
                None => crate::browser::split_comments(&entry.draft.text).0,
            };
            let text = match queue.origins.get(&entry.id) {
                Some(&kind) => smaller_talk_application::queued_preview(kind, &entry.draft.text),
                None => model_notes::display(text),
            };
            let preview = if text.trim().is_empty() {
                entry
                    .draft
                    .attachments
                    .iter()
                    .map(|a| a.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                text.split_whitespace().collect::<Vec<_>>().join(" ")
            };
            let can_steer = queue.steer_available
                && queue.paused.is_none()
                && entry.state == "pending"
                && !waiting;
            let mut line = row()
                .id(element_id("queue-entry", id))
                .h(px(32.))
                .px_2()
                .gap_1()
                .child(icon("queue").text_color(rgb(MUTED)))
                .child(div().flex_1().min_w(px(0.)).truncate().child(preview));
            if sending {
                line = line.child(div().text_xs().text_color(rgb(MUTED)).child("Sending…"));
            } else if uncertain {
                line = line.child(compact_button(element_id("retry-queued", id), "Retry").px_2().py_1()
                    .tooltip(hint("Delivery is uncertain. Check the conversation first; Retry makes this entry eligible after Resume."))
                    .on_click(cx.listener(move |this, _, window, cx| { this.services.queue.retry(RetryQueueInput { chat_id: chat, entry_id: id }); if let Some(state) = this.states.get(&chat) { state.composer.focus_handle(cx).focus(window, cx); } cx.notify(); })));
            } else {
                line = line.child(
                    compact_button(element_id("steer-queued", id), "↪ Steer")
                        .px_2()
                        .py_1()
                        .text_color(rgb(MUTED))
                        .opacity(if can_steer { 1. } else { 0.5 })
                        .tab_stop(can_steer)
                        .tooltip(hint(if waiting {
                            "Answer the pending request before steering"
                        } else if queue.paused.is_some() {
                            "Resume the queue before steering"
                        } else if !queue.steer_available {
                            "Steer is available when a running provider confirms live input support"
                        } else {
                            "Send this message to the running agent now"
                        }))
                        .when(can_steer, |button| {
                            button.on_click(cx.listener(move |this, _, window, cx| {
                                this.services.queue.steer(SteerQueueInput {
                                    chat_id: chat,
                                    entry_id: id,
                                });
                                if let Some(state) = this.states.get(&chat) {
                                    state.composer.focus_handle(cx).focus(window, cx);
                                }
                                cx.notify();
                            }))
                        }),
                );
            }
            if !sending && !uncertain {
                line = line.child(
                    compact_button(element_id("edit-queued", id), "Edit")
                        .text_xs()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.edit_queued_message(chat, id, cx);
                        })),
                );
            }
            line = line.child(
                compact_button(element_id("remove-queued", id), "")
                    .aria_label("Remove queued message")
                    .w(px(28.))
                    .h(px(28.))
                    .px_0()
                    .py_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("trash").text_color(rgb(MUTED)))
                    .opacity(if sending { 0.4 } else { 1. })
                    .tab_stop(!sending)
                    .tooltip(hint("Remove queued message"))
                    .when(!sending, |b| {
                        b.on_click(cx.listener(move |this, _, window, cx| {
                            this.services.queue.remove(RemoveQueueInput {
                                chat_id: chat,
                                entry_id: id,
                            });
                            if let Some(state) = this.states.get(&chat) {
                                state.composer.focus_handle(cx).focus(window, cx);
                            }
                            cx.notify();
                        }))
                    }),
            );
            rows = rows.child(line);
        }
        Some(panel.child(rows).into_any_element())
    }
}
