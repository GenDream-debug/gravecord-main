//! Modal target picker for sending a private sound to the current chat, a DM,
//! or any text channel with 1 click.

use crate::editor::Editor;
use crate::soundboard::contract::SoundboardUiAction;
use crate::ui::color;
use gpui::{
    AnyElement, Context, Entity, FontWeight, SharedString, Window, div, prelude::*, px, rgb, rgba,
};

/// A single destination chat shown inside the Share Picker modal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareTarget {
    pub channel_id: u64,
    pub title: String,
    pub subtitle: String,
    pub is_dm: bool,
}

/// Filters share targets by case-insensitive substring match against title or subtitle.
pub fn filter_share_targets<'a>(targets: &'a [ShareTarget], query: &str) -> Vec<&'a ShareTarget> {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return targets.iter().collect();
    }
    targets
        .iter()
        .filter(|target| {
            target.title.to_ascii_lowercase().contains(&needle)
                || target.subtitle.to_ascii_lowercase().contains(&needle)
        })
        .collect()
}

/// Upload / send feedback state displayed inside the Share Picker modal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SharePickerStatus {
    #[default]
    Idle,
    Uploading,
    Sent,
    Error(String),
}

/// View properties for [`render_share_picker`].
pub struct SharePickerProps<'a> {
    pub sound_id: &'a str,
    pub sound_name: &'a str,
    pub sound_emoji: Option<&'a str>,
    pub accent_color: u32,
    pub current_channel: Option<ShareTarget>,
    pub targets: &'a [ShareTarget],
    pub search_editor: Entity<Editor>,
    pub query: &'a str,
    pub status: &'a SharePickerStatus,
}

fn accent_rgb(hex: u32) -> gpui::Rgba {
    rgb(hex & 0x00FF_FFFF)
}

fn accent_rgba(hex: u32, alpha: u8) -> gpui::Rgba {
    rgba(((hex & 0x00FF_FFFF) << 8) | u32::from(alpha))
}

/// Renders the centered Share Picker modal over a dimmed backdrop.
pub(in crate::ui) fn render_share_picker<V: 'static>(
    props: SharePickerProps<'_>,
    on_action: impl Fn(&mut V, SoundboardUiAction, &mut Window, &mut Context<V>) + Clone + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let accent = props.accent_color & 0x00FF_FFFF;
    let emoji = props.sound_emoji.filter(|s| !s.is_empty()).unwrap_or("🔊");
    let sound_id = props.sound_id.to_owned();
    let is_uploading = matches!(props.status, SharePickerStatus::Uploading);
    let filtered = filter_share_targets(props.targets, props.query);

    let on_close_bg = on_action.clone();
    let on_close_btn = on_action.clone();
    let on_send_current = on_action.clone();

    // Header
    let header = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .min_w_0()
                .child(
                    div()
                        .size(px(34.))
                        .rounded(px(8.))
                        .bg(accent_rgba(accent, 0x26))
                        .border_1()
                        .border_color(accent_rgba(accent, 0x66))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(16.))
                        .child(emoji.to_owned()),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(15.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(color("--text-strong"))
                                .child("Share Sound"),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(color("--text-muted"))
                                .truncate()
                                .child(props.sound_name.to_owned()),
                        ),
                ),
        )
        .child(
            div()
                .id("sb-share-picker-close")
                .size(px(28.))
                .rounded(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(14.))
                .text_color(color("--text-muted"))
                .cursor_pointer()
                .hover(|s| {
                    s.bg(color("--background-surface-higher"))
                        .text_color(color("--text-strong"))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_close_btn(this, SoundboardUiAction::CloseSharePicker, window, cx);
                }))
                .child("✕"),
        );

    let mut modal = div()
        .id("sb-share-picker-modal")
        .w(px(420.))
        .max_w_full()
        .rounded(px(12.))
        .bg(color("--background-base-lower"))
        .border_1()
        .border_color(color("--border-subtle"))
        .p(px(16.))
        .flex()
        .flex_col()
        .gap(px(12.))
        .occlude()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(gpui::MouseButton::Middle, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(header);

    // Primary instant action: Send to Current Chat
    if let Some(current) = &props.current_channel {
        let send_id = sound_id.clone();
        let label = format!("Send to {}", current.title);
        modal = modal.child(
            div()
                .id("sb-share-picker-current")
                .w_full()
                .px(px(12.))
                .py(px(10.))
                .rounded(px(8.))
                .bg(if is_uploading {
                    color("--background-surface-higher")
                } else {
                    accent_rgb(accent)
                })
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .cursor_pointer()
                .hover(|s| s.opacity(0.92))
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_send_current(
                        this,
                        SoundboardUiAction::ShareToCurrentChat(send_id.clone()),
                        window,
                        cx,
                    );
                }))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if is_uploading {
                            color("--text-muted")
                        } else {
                            rgb(0xFFFFFF)
                        })
                        .truncate()
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if is_uploading {
                            color("--text-muted")
                        } else {
                            rgba(0xFFFFFFCC)
                        })
                        .child(if is_uploading { "Sending…" } else { "Send" }),
                ),
        );
    }

    // Search input
    modal = modal.child(
        div()
            .w_full()
            .px(px(10.))
            .py(px(6.))
            .rounded(px(8.))
            .bg(color("--background-surface-higher"))
            .border_1()
            .border_color(color("--border-subtle"))
            .child(props.search_editor.clone()),
    );

    // Target list
    let mut list = div()
        .id("sb-share-picker-list")
        .w_full()
        .max_h(px(260.))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(4.));

    if filtered.is_empty() {
        list = list.child(
            div()
                .w_full()
                .py(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .text_color(color("--text-muted"))
                .child("No matching channels or DMs"),
        );
    } else {
        for target in filtered {
            let channel_id = target.channel_id;
            let send_sound_id = sound_id.clone();
            let on_send_target = on_action.clone();
            let badge = if target.is_dm { "@" } else { "#" };
            list = list.child(
                div()
                    .w_full()
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .hover(|s| s.bg(color("--background-surface-higher")))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .size(px(26.))
                                    .rounded_full()
                                    .bg(color("--background-mod-normal"))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(color("--text-muted"))
                                    .flex_shrink_0()
                                    .child(badge),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(color("--text-default"))
                                            .truncate()
                                            .child(target.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(color("--text-muted"))
                                            .truncate()
                                            .child(target.subtitle.clone()),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("sb-share-send-{channel_id}")))
                            .px(px(10.))
                            .py(px(4.))
                            .rounded(px(6.))
                            .bg(color("--background-mod-normal"))
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color("--text-strong"))
                            .flex_shrink_0()
                            .cursor_pointer()
                            .hover(|s| s.bg(accent_rgb(accent)).text_color(rgb(0xFFFFFF)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_send_target(
                                    this,
                                    SoundboardUiAction::ShareToChannel {
                                        sound_id: send_sound_id.clone(),
                                        channel_id,
                                    },
                                    window,
                                    cx,
                                );
                            }))
                            .child("Send"),
                    ),
            );
        }
    }

    modal = modal.child(list);

    // Status banner
    match props.status {
        SharePickerStatus::Idle => {}
        SharePickerStatus::Uploading => {
            modal = modal.child(
                div()
                    .w_full()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(accent_rgba(accent, 0x20))
                    .text_size(px(12.))
                    .text_color(color("--text-default"))
                    .child("Preparing and uploading sound…"),
            );
        }
        SharePickerStatus::Sent => {
            modal = modal.child(
                div()
                    .w_full()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(rgba(0x23A5_5929))
                    .border_1()
                    .border_color(rgba(0x23A5_5980))
                    .text_size(px(12.))
                    .text_color(rgb(0x57F287))
                    .child("Sound shared!"),
            );
        }
        SharePickerStatus::Error(err) => {
            modal = modal.child(
                div()
                    .w_full()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(rgba(0xED42_4524))
                    .border_1()
                    .border_color(rgba(0xED42_4566))
                    .text_size(px(12.))
                    .text_color(rgb(0xFF7B7D))
                    .child(err.clone()),
            );
        }
    }

    // Backdrop wrapper
    div()
        .id("sb-share-picker-backdrop")
        .occlude()
        .absolute()
        .inset_0()
        .bg(rgba(0x0000_0099))
        .flex()
        .items_center()
        .justify_center()
        .p(px(16.))
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                on_close_bg(this, SoundboardUiAction::CloseSharePicker, window, cx);
            }),
        )
        .on_mouse_down(gpui::MouseButton::Middle, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(modal)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_targets() -> Vec<ShareTarget> {
        vec![
            ShareTarget {
                channel_id: 1,
                title: "alex".to_owned(),
                subtitle: "Direct Message".to_owned(),
                is_dm: true,
            },
            ShareTarget {
                channel_id: 2,
                title: "voice-chat".to_owned(),
                subtitle: "Graveyard Gaming".to_owned(),
                is_dm: false,
            },
            ShareTarget {
                channel_id: 3,
                title: "clips".to_owned(),
                subtitle: "Midnight Lounge".to_owned(),
                is_dm: false,
            },
        ]
    }

    #[test]
    fn filter_share_targets_empty_returns_all() {
        let targets = sample_targets();
        let res = filter_share_targets(&targets, "   ");
        assert_eq!(res.len(), 3);
    }

    #[test]
    fn filter_share_targets_matches_title_and_subtitle_case_insensitively() {
        let targets = sample_targets();
        let by_title = filter_share_targets(&targets, "VOICE");
        assert_eq!(by_title.len(), 1);
        assert_eq!(by_title[0].channel_id, 2);

        let by_subtitle = filter_share_targets(&targets, "midnight");
        assert_eq!(by_subtitle.len(), 1);
        assert_eq!(by_subtitle[0].channel_id, 3);

        let none = filter_share_targets(&targets, "nonexistent");
        assert!(none.is_empty());
    }
}
