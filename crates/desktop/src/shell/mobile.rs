//! Settings for the opt-in mobile reader. Pairing is approved here, on the Mac.
use super::settings::{
    SettingsSection, caption, control, feature_page, separator, setting_row, setting_text, surface,
    toggle_row,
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
        .flex_shrink_0()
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
            "Use chats on a paired phone",
            "Phones you approve can read all unarchived chats on this network. You choose which may also control them.",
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
            "New phones are read-only until you allow chat control. Removing a phone blocks future access.",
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
        let mut pairing = surface();
        if certificate.is_file() {
            pairing = pairing.child(
                setting_row()
                    .child(setting_text(
                        "Set up your iPhone once",
                        "AirDrop Smaller Talk.cer to your iPhone and install the profile. Then turn on trust in Settings → General → About → Certificate Trust Settings.",
                    ))
                    .child(button("mobile-certificate", "Show certificate", cx, move |_, _, cx| {
                        cx.reveal_path(&certificate);
                    })),
            ).child(separator());
        }
        pairing = pairing.child(
            setting_row()
                .child(setting_text("Open on your phone using the same Wi-Fi", url))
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
            pairing = pairing
                .child(separator())
                .child(setting_row().child(setting_text(
                    format!("Pairing code {code}"),
                    "Enter this code on your phone within two minutes.",
                )));
        }
        if let Some(confirmation) = status.pending {
            let approved = confirmation.clone();
            let remembered = confirmation.clone();
            pairing = pairing.child(separator()).child(
                setting_row().child(setting_text(
                    format!("Does your phone show {confirmation}?"),
                    "Approval lasts 30 days. Remembering this phone renews access for 30 days each time you use it.",
                )),
            ).child(
                setting_row().flex_wrap()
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
            let allowed = device.control;
            devices = devices.when(index > 0, |d| d.child(separator())).child(
                setting_row()
                    .child(setting_text(
                        format!("Phone paired {}", date(device.created)),
                        format!(
                            "{} {} {}",
                            if device.control {
                                "Can send, stop, answer requests and manage chats."
                            } else {
                                "Read-only."
                            },
                            if device.remembered {
                                "Access renews on use and expires"
                            } else {
                                "Access expires"
                            },
                            date(device.expires)
                        ),
                    ))
                    .child(button(
                        ("mobile-control", index),
                        if device.control {
                            "Make read-only"
                        } else {
                            "Allow chat control"
                        },
                        cx,
                        move |this, _, cx| {
                            if let Some(mobile) = &this.mobile
                                && let Err(error) = mobile.set_control(id, !allowed)
                            {
                                this.banner = Some(error.to_string());
                            }
                            cx.notify();
                        },
                    ))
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
        std::fs::create_dir_all(dir.join("AirDrop")).unwrap();
        std::fs::write(dir.join("AirDrop/Smaller Talk.cer"), issued.cert.der()).unwrap();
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

        click("Use chats on a paired phone", cx);
        assert!(
            mobile.status().url.is_some(),
            "{:?}",
            mobile.status().problem
        );
        for width in [1100., 640.] {
            cx.simulate_resize(gpui::size(px(width), px(800.)));
            cx.run_until_parked();
            let edge = cx
                .debug_bounds("Use chats on a paired phone")
                .unwrap()
                .right();
            for label in ["Show certificate", "Pair a phone"] {
                let button = cx.debug_bounds(label).unwrap();
                assert!(
                    (button.right() - edge).abs() <= px(1.),
                    "{label} at {width}: {button:?}, expected right edge {edge:?}"
                );
            }
        }
        click("Pair a phone", cx);
        assert_eq!(mobile.status().code.map(|c| c.len()), Some(8));
        click("Use chats on a paired phone", cx);
        assert_eq!(mobile.status().url, None);
        assert_eq!(mobile.status().code, None);
    }
}
