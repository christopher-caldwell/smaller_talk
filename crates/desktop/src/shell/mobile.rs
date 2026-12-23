//! Settings for the opt-in mobile reader. Pairing is approved here, on the Mac.
use super::settings::{
    SettingsSection, caption, control, feature_page, separator, setting_row, surface, toggle_row,
};
use super::*;
use smaller_talk_mobile::Mobile;

/// Enabling explicitly confirms the current Wi-Fi address.
fn apply(mobile: &Mobile, runtime: &tokio::runtime::Handle, enabled: bool) {
    runtime.block_on(async {
        if enabled {
            // A failure is kept in the status the page shows.
            let _ = mobile.enable().await;
        } else {
            mobile.stop().await;
        }
    });
}

fn button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    cx: &Context<ChatsView>,
    action: impl Fn(&mut ChatsView, &mut Window, &mut Context<ChatsView>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    control(id, cx, action)
        .debug_selector(move || label.into())
        .px_2()
        .py_1()
        .aria_label(label)
        .child(label)
}

impl ChatsView {
    pub(crate) fn enable_mobile(&mut self, mobile: Arc<Mobile>) {
        self.mobile = Some(mobile);
    }

    /// Pairing state changes off the window, so look again while the page is showing.
    pub(super) fn watch_mobile(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(500))
                    .await;
                let watching = this.update(cx, |this, cx| {
                    let showing = this.settings_open
                        && this.settings_section == SettingsSection::MobileAccess;
                    if showing {
                        cx.notify();
                    }
                    showing
                });
                if !matches!(watching, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn render_mobile_page(
        &self,
        settings: &AppSettings,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let row = toggle_row(
            "mobile-access-enabled",
            "Read chats on a paired phone",
            "Serve a read-only view over HTTPS to phones you approve, on this network only.",
            self.mobile
                .is_some()
                .then_some(settings.mobile_access_enabled),
            cx,
            |this, _, cx| {
                let mut next = this.settings_for_edit();
                next.mobile_access_enabled = !next.mobile_access_enabled;
                if let Some(mobile) = &this.mobile {
                    apply(mobile, &this.services.runtime, next.mobile_access_enabled);
                }
                this.save_global(next, cx);
            },
        );
        let mut page = feature_page(
            row,
            "Off by default. A paired phone can read every unarchived chat, including anything \
             sensitive in it. It cannot send, approve or stop. Removing a phone cannot erase \
             what it has already shown. For setup help see \
             docs/mobile-setup.md.",
        );
        let Some(mobile) = &self.mobile else {
            return page;
        };
        let status = mobile.status();
        if let Some(problem) = status.problem {
            page = page.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(DANGER))
                    .child(problem),
            );
        }
        let Some(url) = status.url else {
            return page;
        };
        let certificate = mobile.phone_certificate();
        if certificate.is_file() {
            let instructions = "AirDrop Smaller Talk.cer to your phone. Install the profile, then enable it under Settings → General → About → Certificate Trust Settings.";
            page = page.child(
                surface().child(
                    setting_row()
                        .child(div().flex_1().text_size(px(13.)).child(instructions))
                        .child(button(
                            "mobile-certificate",
                            "Show certificate",
                            cx,
                            move |_, _, cx| {
                                cx.reveal_path(&certificate);
                            },
                        )),
                ),
            );
        }
        let mut pairing = surface().child(
            setting_row()
                .child(
                    div()
                        .flex_1()
                        .text_size(px(13.))
                        .child(format!("Open {url}")),
                )
                .when(status.code.is_none() && status.pending.is_none(), |r| {
                    r.child(button("mobile-pair", "Pair a phone", cx, |this, _, cx| {
                        if let Some(mobile) = &this.mobile {
                            mobile.open_pairing();
                        }
                        cx.notify();
                    }))
                }),
        );
        if let Some(code) = status.code {
            pairing = pairing.child(separator()).child(
                setting_row().child(
                    div()
                        .flex_1()
                        .text_size(px(15.))
                        .child(format!("Enter {code} on the phone within two minutes")),
                ),
            );
        }
        if let Some(confirmation) = status.pending {
            let approved = confirmation.clone();
            let remembered = confirmation.clone();
            pairing = pairing.child(caption("Approve for 30 days. Remembering renews access for another 30 days on use. Remove the phone here at any time."));
            pairing = pairing.child(separator()).child(
                setting_row()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .child(format!("Does the phone show {confirmation}?")),
                    )
                    .child(button(
                        "mobile-approve",
                        "Approve",
                        cx,
                        move |this, _, cx| {
                            if let Some(mobile) = &this.mobile
                                && let Err(error) = mobile.approve(&approved)
                            {
                                this.banner = Some(error.to_string());
                            }
                            cx.notify();
                        },
                    ))
                    .child(button(
                        "mobile-remember",
                        "Approve & remember",
                        cx,
                        move |this, _, cx| {
                            if let Some(mobile) = &this.mobile
                                && let Err(error) = mobile.approve_remembered(&remembered)
                            {
                                this.banner = Some(error.to_string());
                            }
                            cx.notify();
                        },
                    ))
                    .child(button("mobile-reject", "Decline", cx, |this, _, cx| {
                        if let Some(mobile) = &this.mobile {
                            mobile.cancel_pairing();
                        }
                        cx.notify();
                    })),
            );
        }
        page = page.child(pairing);
        if status.devices.is_empty() {
            return page.child(caption("No paired phones."));
        }
        let mut devices = surface();
        for (index, device) in status.devices.into_iter().enumerate() {
            let date = |seconds: u64| {
                chrono::DateTime::from_timestamp(seconds as i64, 0)
                    .map(|t| {
                        t.with_timezone(&chrono::Local)
                            .format("%b %-d, %H:%M")
                            .to_string()
                    })
                    .unwrap_or_default()
            };
            let id = device.id;
            devices = devices.when(index > 0, |d| d.child(separator())).child(
                setting_row()
                    .child(div().flex_1().text_size(px(13.)).child(format!(
                        "Phone paired {}, {} {}",
                        date(device.created),
                        if device.remembered {
                            "renews on use, valid through"
                        } else {
                            "expires"
                        },
                        date(device.expires)
                    )))
                    .child(button(
                        ("mobile-revoke", index),
                        "Remove",
                        cx,
                        move |this, _, cx| {
                            if let Some(mobile) = &this.mobile
                                && let Err(error) = mobile.revoke(id)
                            {
                                this.banner = Some(error.to_string());
                            }
                            cx.notify();
                        },
                    )),
            );
        }
        page.child(devices)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::run_blocks::tests::{Harness, click};
    use gpui::TestAppContext;
    use smaller_talk_application::{LiveMonitor, MonitorService};
    use smaller_talk_database::{
        SqliteChangeFeed, SqliteChatStore, create_empty_database, migrate_existing, open_existing,
    };

    /// The page turns the listener on and off, and shows the pairing code only when asked.
    #[gpui::test]
    fn the_settings_page_drives_the_listener(cx: &mut TestAppContext) {
        let mut harness = Harness::new();
        let (view, cx) = harness.open("Synthetic reply", cx);
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("chats.sqlite3");
        let store = harness.runtime.block_on(async {
            create_empty_database(&database).await.unwrap();
            migrate_existing(&database).await.unwrap();
            Arc::new(SqliteChatStore::new(
                open_existing(&database).await.unwrap(),
            ))
        });
        let issued = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let dir = temp.path().join("mobile");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cert.pem"), issued.cert.pem()).unwrap();
        std::fs::write(dir.join("key.pem"), issued.signing_key.serialize_pem()).unwrap();
        std::fs::write(
            dir.join("config.json"),
            r#"{"hostname":"localhost","address":"127.0.0.1","port":0,
                "certificate":"cert.pem","key":"key.pem"}"#,
        )
        .unwrap();
        let mobile = Arc::new(Mobile::new(
            dir,
            Arc::new(MonitorService::new(
                store.clone(),
                store.clone(),
                store,
                Arc::new(SqliteChangeFeed::new(database)),
                Arc::new(LiveMonitor::new(None)),
            )),
        ));
        view.update_in(cx, |view, window, cx| {
            view.enable_mobile(mobile.clone());
            view.open_settings(window, cx);
            view.select_settings_section(SettingsSection::MobileAccess);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(mobile.status().url, None, "off by default");

        click("Read chats on a paired phone", cx);
        assert!(
            mobile.status().url.is_some(),
            "{:?}",
            mobile.status().problem
        );
        click("Pair a phone", cx);
        assert_eq!(mobile.status().code.map(|c| c.len()), Some(8));
        click("Read chats on a paired phone", cx);
        assert_eq!(mobile.status().url, None);
        assert_eq!(mobile.status().code, None);
    }
}
