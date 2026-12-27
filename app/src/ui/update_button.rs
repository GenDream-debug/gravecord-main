//! The title bar's update button and its confirmation. Module 596339: `AutoUpdateStore` holds the updater's state and the
//! button (`ag`) is the last item of the bar's trailing group, after Help. While the update downloads
//! (`UPDATE_AVAILABLE`) it shows the download icon in `GREEN_360`, disabled, tooltip "Downloading Update", the arrow
//! bouncing (`arrowBounce_qHpu2N`: 2px, 2s, ease-in-out); once downloaded (`UPDATE_DOWNLOADED`) it is live, tooltip
//! "Update Ready!". A click installs at once, except while connected to voice, where a confirmation first says the call
//! drops briefly ("Briefly leave voice?", "Update anyway!"). The button's box is the bar's own (`clickable_fErCLM`: 24
//! square, 6 radius, hover `--background-mod-normal`, disabled at half opacity and no hover). No golden shows it, so it
//! is built from the module and the stylesheet.

use super::modal::{self, Tone};
use super::plugin_hooks::voice_rejoin::Settings;
use super::tooltip::{Side, Tip};
use super::{Root, color};
use crate::plugins::voice_rejoin::SavedVoiceState;
use crate::updater::{self, State};
use gpui::{
    Animation, AnimationExt, AnyElement, Context, IntoElement, SharedString, div, ease_in_out,
    prelude::*, px, svg,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Whether the "Briefly leave voice?" question is up.
static CONFIRMING: AtomicBool = AtomicBool::new(false);
/// Prevents spawning two setup processes if the user clicks "Update Ready!" repeatedly while waiting for handover.
static INSTALLING: AtomicBool = AtomicBool::new(false);
/// Whether the release notes section inside the floating update banner is expanded.
static NOTES_EXPANDED: AtomicBool = AtomicBool::new(false);

/// The call an update ended ([`Root::keep_call_for_update`]).
const CALL_KEY: &str = "update.call";

fn rejoin_rule() -> Settings {
    Settings {
        delay_secs: 0,
        timeout_secs: 120,
        prevent_mode: "dms".to_owned(),
        apply_only_to_dms: false,
    }
}

/// What the button reads from the updater's state: its tooltip and whether it is live.
pub(super) fn presentation(state: &State) -> Option<(&'static str, bool)> {
    match state {
        State::NotAvailable => None,
        State::Available { .. } => Some(("Update Available", false)),
        State::Downloading { .. } => Some((dc_intl::tr("Downloading Update"), false)),
        State::Ready { .. } => Some((dc_intl::tr("Update Ready!"), true)),
    }
}

/// `arrowBounce_qHpu2N`: -2px, then 0 at the half way point, then -2px again, each leg eased.
fn bounce(progress: f32) -> f32 {
    let leg = if progress < 0.5 {
        progress * 2.
    } else {
        (1. - progress) * 2.
    };
    -2. + 2. * ease_in_out(leg)
}

impl Root {
    pub(super) fn update_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (tip, live) = presentation(&updater::state())?;
        let icon = svg()
            .path("icons/lb_download.svg")
            .size(px(18.))
            .flex_none()
            .relative()
            .text_color(color("--green-360"));
        let icon = if live {
            icon.into_any_element()
        } else {
            icon.with_animation(
                "update-arrow",
                Animation::new(Duration::from_secs(2)).repeat(),
                |icon, progress| icon.top(px(bounce(progress))),
            )
            .into_any_element()
        };
        let base = div().id("update");
        let stop = if live {
            self.title_stop(base, "update", 6., cx)
        } else {
            base
        };
        let button = stop
            .size(px(24.))
            .rounded(px(6.))
            .flex()
            .items_center()
            .justify_center()
            .when(live, |button| {
                button
                    .cursor_pointer()
                    .hover(|style| style.bg(color("--background-mod-normal")))
                    .on_click(cx.listener(|this, _, _, cx| this.update_clicked(cx)))
            })
            .when(!live, |button| button.opacity(0.5))
            .child(icon);
        Some(
            self.with_tip("update-button", Tip::text(tip, Side::Bottom), button, cx)
                .occlude()
                .mr(px(16.))
                .into_any_element(),
        )
    }

    /// `handleInstallDownload`.
    pub(in crate::ui) fn update_clicked(&mut self, cx: &mut Context<Self>) {
        if !matches!(updater::state(), State::Ready { .. }) {
            return;
        }
        if self.call.as_ref().is_some_and(|call| call.connected) {
            CONFIRMING.store(true, Ordering::Relaxed);
            cx.notify();
        } else {
            self.update_install(cx);
        }
    }

    /// `AUTO_UPDATER_QUIT_AND_INSTALL`: starts the verified setup file. The window stays in use while the setup writes the
    /// new files; the setup closes it (`QuitForSetup`) when they are ready to be swapped in. An AppImage is replaced
    /// already, so the app quits at once.
    fn update_install(&mut self, cx: &mut Context<Self>) {
        /// The setup has failed when it has not closed the app by now: the button works again.
        const SETUP_TIME: Duration = Duration::from_secs(30);
        CONFIRMING.store(false, Ordering::Relaxed);
        if INSTALLING.swap(true, Ordering::AcqRel) {
            return;
        }
        self.flush_draft(cx);
        self.better_backreading_save_current();
        self.flush_audio_sync();
        crate::storage::flush();
        super::plugin_hooks::message_logger_enhanced_flush();
        match updater::quit_and_install() {
            Ok(()) => {
                self.keep_call_for_update();
                if cfg!(target_os = "linux") || updater::status().portable {
                    crate::storage::flush();
                    cx.quit();
                    return;
                }
                cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(SETUP_TIME).await;
                    INSTALLING.store(false, Ordering::Release);
                })
                .detach();
            }
            Err(error) => {
                INSTALLING.store(false, Ordering::Release);
                tracing::warn!(error = %format!("{error:#}"), "the update could not be started");
                self.put_app_toast("The update could not be started.".to_owned(), false, cx);
            }
        }
    }

    /// Sleek, non-intrusive floating update banner/toast (never shown in capture runs).
    pub(super) fn update_banner_layer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if crate::storage::is_capture_run() {
            return None;
        }
        let state = updater::state();
        let status = updater::status();
        if status.dismissed_later {
            return None;
        }
        let (version, badge_text, is_ready, is_downloading) = match &state {
            State::NotAvailable => return None,
            State::Available { version } => (version.clone(), "Update available", false, false),
            State::Downloading { version } => (version.clone(), "Downloading update…", false, true),
            State::Ready { version } => (version.clone(), "Update ready to install", true, false),
        };
        let notes = status.notes.clone().unwrap_or_default();
        let expanded = NOTES_EXPANDED.load(Ordering::Relaxed);
        let pct = status
            .progress
            .map(|(done, total)| (done.saturating_mul(100) / total.max(1)).min(100) as f32);
        let ver_skip = version.clone();

        let action_btn = |id: &'static str, label_txt: &'static str, primary: bool| {
            div()
                .id(id)
                .cursor_pointer()
                .rounded(px(6.))
                .px(px(10.))
                .py(px(5.))
                .bg(if primary {
                    color("--background-brand")
                } else {
                    color("--background-mod-normal")
                })
                .hover(|s| {
                    s.bg(if primary {
                        color("--brand-560")
                    } else {
                        color("--background-mod-strong")
                    })
                })
                .text_size(px(12.))
                .font_weight(gpui::FontWeight(600.))
                .text_color(if primary {
                    gpui::white().into()
                } else {
                    color("--text-strong")
                })
                .child(label_txt)
        };

        Some(
            div()
                .id("update-floating-toast")
                .occlude()
                .absolute()
                .top(px(44.))
                .right(px(16.))
                .w(px(340.))
                .p(px(12.))
                .rounded(px(10.))
                .border_1()
                .border_color(color("--border-subtle"))
                .bg(color("--background-surface-higher"))
                .shadow(vec![super::shadow_high()])
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(gpui::FontWeight(600.))
                                        .text_color(color("--text-strong"))
                                        .child(format!("{badge_text} · {version}")),
                                )
                                .when_some(status.progress, |d, (done, total)| {
                                    d.child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(color("--text-subtle"))
                                            .child(format!(
                                                "{:.1} / {:.1} MB ({}%)",
                                                done as f64 / 1_000_000.,
                                                total as f64 / 1_000_000.,
                                                done.saturating_mul(100) / total.max(1)
                                            )),
                                    )
                                }),
                        )
                        .when(!notes.is_empty(), |d| {
                            d.child(
                                div()
                                    .id("update-toast-notes-toggle")
                                    .cursor_pointer()
                                    .px(px(6.))
                                    .py(px(2.))
                                    .rounded(px(4.))
                                    .text_size(px(11.))
                                    .text_color(color("--text-link"))
                                    .hover(|s| s.bg(color("--background-mod-subtle")))
                                    .child(if expanded {
                                        "Hide notes"
                                    } else {
                                        "Release notes"
                                    })
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        let next = !NOTES_EXPANDED.load(Ordering::Relaxed);
                                        NOTES_EXPANDED.store(next, Ordering::Relaxed);
                                        cx.notify();
                                    })),
                            )
                        }),
                )
                .when_some(pct.filter(|_| is_downloading), |d, pct| {
                    d.child(
                        div()
                            .w_full()
                            .h(px(5.))
                            .rounded(px(3.))
                            .bg(color("--background-mod-subtle"))
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(pct / 100.))
                                    .bg(color("--green-360")),
                            ),
                    )
                })
                .when(expanded && !notes.is_empty(), |d| {
                    d.child(
                        div()
                            .id("update-toast-notes-body")
                            .max_h(px(120.))
                            .overflow_y_scroll()
                            .p(px(8.))
                            .rounded(px(6.))
                            .bg(color("--background-mod-subtle"))
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(color("--text-default"))
                            .child(notes),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(6.))
                        .when(!is_downloading, |row| {
                            row.child(
                                action_btn("update-toast-skip", "Skip this version", false)
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        updater::skip_version(&ver_skip);
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(action_btn("update-toast-later", "Later", false).on_click(
                            cx.listener(|_, _, _, cx| {
                                updater::dismiss_later();
                                cx.notify();
                            }),
                        ))
                        .when(!is_downloading, |row| {
                            if is_ready {
                                row.child(
                                    action_btn("update-toast-restart", "Update & Restart", true)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.update_clicked(cx);
                                        })),
                                )
                            } else {
                                row.child(
                                    action_btn("update-toast-download", "Download & Update", true)
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            updater::start_download();
                                            cx.notify();
                                        })),
                                )
                            }
                        }),
                )
                .into_any_element(),
        )
    }

    /// Notes the call an update is about to end, for the version it starts.
    fn keep_call_for_update(&self) {
        let Some(call) = self.call.as_ref().filter(|call| call.connected) else {
            return;
        };
        let saved = SavedVoiceState {
            guild_id: (call.guild != 0).then_some(call.guild),
            channel_id: call.channel,
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
        };
        if let Ok(saved) = serde_json::to_value(saved) {
            crate::storage::set(CALL_KEY, saved);
        }
    }

    /// Joins the call the last update ended, once the first READY of the new version is in. Not in the official client.
    /// A DM call nobody is in any more is left alone: joining it would ring the other person.
    pub(super) fn rejoin_call_after_update(&mut self, cx: &mut Context<Self>) {
        let Some(saved) = crate::storage::get(CALL_KEY) else {
            return;
        };
        crate::storage::remove(CALL_KEY);
        let Ok(saved) = serde_json::from_value::<SavedVoiceState>(saved) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            // The guilds' voice states follow READY.
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let _ = this.update(cx, |root, cx| {
                let joined = root.rejoin_saved_call(&saved, true, &rejoin_rule(), cx);
                tracing::info!(joined, "the call from before the update");
            });
        })
        .detach();
    }

    /// The question asked while connected to voice.
    pub(super) fn update_dialog_layer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !CONFIRMING.load(Ordering::Relaxed) {
            return None;
        }
        let close =
            || -> modal::Handler { Box::new(|_, _, _| CONFIRMING.store(false, Ordering::Relaxed)) };
        Some(modal::render(
            modal::Spec {
                id: "update-confirm",
                title: "Briefly leave voice?".into(),
                subtitle: Some(
                    div()
                        .child(SharedString::from(
                            "Updating gravecord while in a voice channel will cause you to leave briefly. You're probably going to update anyway but, you know, just warning you.",
                        ))
                        .into_any_element(),
                ),
                body: None,
                buttons: vec![
                    modal::button("update-cancel", "Cancel", Tone::Secondary, |_, _, _| {
                        CONFIRMING.store(false, Ordering::Relaxed);
                    }),
                    modal::button(
                        "update-anyway",
                        "Update anyway!",
                        Tone::Critical,
                        |this, _, cx| this.update_install(cx),
                    ),
                ],
                close: close(),
            },
            cx,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_button_follows_the_updater_state() {
        assert_eq!(presentation(&State::NotAvailable), None);
        assert_eq!(
            presentation(&State::Downloading {
                version: "1.0.0".into()
            }),
            Some(("Downloading Update", false))
        );
        assert_eq!(
            presentation(&State::Ready {
                version: "1.0.0".into()
            }),
            Some(("Update Ready!", true))
        );
    }

    #[test]
    fn the_arrow_bounces_between_minus_two_and_zero() {
        assert_eq!(bounce(0.), -2.);
        assert!((bounce(0.5) - 0.).abs() < 1e-4);
        assert!((bounce(1.) - -2.).abs() < 1e-4);
        assert!((bounce(0.25) - bounce(0.75)).abs() < 1e-4);
    }
}
