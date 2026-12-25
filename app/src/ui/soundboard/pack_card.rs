//! Compact Discord-native in-chat Sound Pack card rendered for `gravecord-pack:v1:...`
//! messages with 1-click **Import Pack**.

use crate::soundboard::contract::format_duration_ms;
use crate::soundboard::pack::SoundPackTokenPayload;
use crate::ui::color;
use gpui::{AnyElement, Context, FontWeight, SharedString, Window, div, prelude::*, px, rgb, rgba};

/// Import lifecycle state for an in-chat sound pack card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackCardStatus {
    Idle,
    Importing,
    Imported { count: usize, skipped: usize },
    Error(String),
}

/// Props passed to [`render_pack_card`].
#[derive(Clone, Debug)]
pub struct PackCardProps {
    pub message_id: u64,
    pub author_name: String,
    pub payload: SoundPackTokenPayload,
    pub status: PackCardStatus,
}

/// Actions emitted by [`render_pack_card`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackCardAction {
    ImportPack,
}

fn accent_rgb(hex: u32) -> gpui::Rgba {
    rgb(hex & 0x00FF_FFFF)
}

fn accent_rgba(hex: u32, alpha: u8) -> gpui::Rgba {
    rgba(((hex & 0x00FF_FFFF) << 8) | u32::from(alpha))
}

/// Renders a compact in-chat Sound Pack card with 1-click **Import Pack**.
pub(in crate::ui) fn render_pack_card<V: 'static>(
    props: &PackCardProps,
    on_action: impl Fn(&mut V, PackCardAction, &mut Window, &mut Context<V>) + Clone + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let accent = props.payload.accent_color & 0x00FF_FFFF;
    let total_ms = props.payload.total_duration_ms.min(u32::MAX as u64) as u32;
    let dur_label = format_duration_ms(total_ms);
    let count = props.payload.clip_count;
    let preview_list = if props.payload.sample_names.is_empty() {
        format!("{count} sounds")
    } else {
        let joined = props.payload.sample_names.join(" · ");
        if count as usize > props.payload.sample_names.len() {
            format!(
                "{joined} +{} more",
                count as usize - props.payload.sample_names.len()
            )
        } else {
            joined
        }
    };

    let is_importing = matches!(props.status, PackCardStatus::Importing);
    let on_import = on_action;

    let mut card = div()
        .id(SharedString::from(format!(
            "sb-pack-card-{}",
            props.message_id
        )))
        .w_full()
        .max_w(px(460.))
        .rounded(px(10.))
        .bg(color("--background-base-lower"))
        .border_1()
        .border_color(accent_rgba(accent, 0x66))
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(8.));

    let row = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .size(px(42.))
                .rounded(px(10.))
                .bg(accent_rgba(accent, 0x26))
                .border_1()
                .border_color(accent_rgba(accent, 0x66))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(20.))
                .child("📦"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(color("--text-strong"))
                                .truncate()
                                .child(format!("{} Pack", props.payload.category)),
                        )
                        .child(
                            div()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(accent_rgba(accent, 0x24))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(accent_rgb(accent))
                                .child(format!("{count} sounds · {dur_label}")),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(color("--text-muted"))
                        .truncate()
                        .child(format!("Shared by {} — {preview_list}", props.author_name)),
                ),
        )
        .child(match &props.status {
            PackCardStatus::Imported { count, skipped } => div()
                .px(px(10.))
                .py(px(5.))
                .rounded(px(6.))
                .bg(rgba(0x23A5_5929))
                .border_1()
                .border_color(rgba(0x23A5_5980))
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0x57F287))
                .child(if *skipped > 0 {
                    format!("Imported {count} ✓")
                } else {
                    "Imported ✓".to_owned()
                })
                .into_any_element(),
            _ => div()
                .id(SharedString::from(format!(
                    "sb-pack-import-{}",
                    props.message_id
                )))
                .px(px(11.))
                .py(px(6.))
                .rounded(px(6.))
                .bg(if is_importing {
                    color("--background-surface-higher")
                } else {
                    accent_rgb(accent)
                })
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if is_importing {
                    color("--text-muted")
                } else {
                    rgb(0xFFFFFF)
                })
                .cursor_pointer()
                .hover(|s| s.opacity(0.9))
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_import(this, PackCardAction::ImportPack, window, cx);
                }))
                .child(if is_importing {
                    "Importing…"
                } else {
                    "Import Pack"
                })
                .into_any_element(),
        });

    card = card.child(row);
    if let PackCardStatus::Error(err) = &props.status {
        card = card.child(
            div()
                .text_size(px(11.))
                .text_color(rgb(0xED4245))
                .child(err.clone()),
        );
    }
    card.into_any_element()
}
