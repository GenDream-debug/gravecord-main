//! Discord-native in-chat Sound Card rendered whenever a message contains a
//! `gravecord-sound:v1:...` share token.

use crate::soundboard::contract::{
    PrivateSoundId, SHARE_WAVEFORM_BINS, SoundSharePayload, format_duration_ms,
};
use crate::ui::color;
use gpui::{AnyElement, Context, FontWeight, SharedString, Window, div, prelude::*, px, rgb, rgba};

/// Download / import lifecycle state for an in-chat shared sound card.
#[derive(Clone, Debug, PartialEq)]
pub enum ShareCardStatus {
    Idle,
    Loading,
    Ready,
    Saved(PrivateSoundId),
    Error(String),
}

/// View properties for rendering one shared sound card in the chat timeline.
#[derive(Clone, Debug)]
pub struct ShareCardProps {
    pub message_id: u64,
    pub author_name: String,
    pub payload: SoundSharePayload,
    pub status: ShareCardStatus,
    pub existing_id: Option<PrivateSoundId>,
    pub previewing: bool,
    pub preview_progress: f32,
    pub in_call: bool,
    pub raw_code_expanded: bool,
    pub raw_code: String,
}

/// User actions emitted by [`render_share_card`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareCardAction {
    TogglePreview,
    AddToLibrary { allow_duplicate: bool },
    PlayInCall(PrivateSoundId),
    ToggleRawCode,
    CopyRawCode,
}

fn accent_rgb(hex: u32) -> gpui::Rgba {
    rgb(hex & 0x00FF_FFFF)
}

fn accent_rgba(hex: u32, alpha: u8) -> gpui::Rgba {
    rgba(((hex & 0x00FF_FFFF) << 8) | u32::from(alpha))
}

fn normalized_bars(peaks: &[u8]) -> Vec<u8> {
    if peaks.is_empty() {
        return vec![48; SHARE_WAVEFORM_BINS];
    }
    if peaks.len() >= SHARE_WAVEFORM_BINS {
        return peaks[..SHARE_WAVEFORM_BINS].to_vec();
    }
    let mut out = peaks.to_vec();
    out.resize(SHARE_WAVEFORM_BINS, 28);
    out
}

/// Renders a polished Discord-native shared sound card inside a chat message.
pub(in crate::ui) fn render_share_card<V: 'static>(
    props: &ShareCardProps,
    on_action: impl Fn(&mut V, ShareCardAction, &mut Window, &mut Context<V>) + Clone + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let accent = props.payload.accent_color & 0x00FF_FFFF;
    let emoji = props
        .payload
        .emoji
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("🔊");
    let duration_label = format_duration_ms(props.payload.duration_ms);
    let bars = normalized_bars(&props.payload.waveform_peaks);
    let progress = if props.preview_progress.is_finite() {
        props.preview_progress.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let active_bar_count = if props.previewing {
        ((progress * bars.len() as f32).ceil() as usize).min(bars.len())
    } else {
        0
    };

    let saved_id = match &props.status {
        ShareCardStatus::Saved(id) => Some(id.clone()),
        _ => props.existing_id.clone(),
    };
    let is_loading = matches!(props.status, ShareCardStatus::Loading);

    let id_base = SharedString::from(format!("sb-share-card-{}", props.message_id));

    let play_glyph = if is_loading {
        "…"
    } else if props.previewing {
        "❚❚"
    } else {
        "▶"
    };

    let on_preview = on_action.clone();
    let on_add = on_action.clone();
    let on_add_copy = on_action.clone();
    let on_play_call = on_action.clone();
    let on_toggle_raw = on_action.clone();
    let on_copy_raw = on_action;

    let mut card = div()
        .id(id_base)
        .w_full()
        .max_w(px(520.))
        .rounded(px(10.))
        .bg(color("--background-base-lower"))
        .border_1()
        .border_color(accent_rgba(accent, 0x55))
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(10.));

    // Main horizontal studio row
    let mut main_row = div().w_full().flex().flex_row().items_center().gap(px(12.));

    // Left: accent-tinted emoji badge + circular play/pause preview button
    let left_col = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .flex_shrink_0()
        .child(
            div()
                .size(px(44.))
                .rounded(px(10.))
                .bg(accent_rgba(accent, 0x26))
                .border_1()
                .border_color(accent_rgba(accent, 0x66))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(20.))
                .child(emoji.to_owned()),
        )
        .child(
            div()
                .id(SharedString::from(format!(
                    "sb-share-play-{}",
                    props.message_id
                )))
                .size(px(32.))
                .rounded_full()
                .bg(if props.previewing {
                    accent_rgb(accent)
                } else {
                    color("--background-surface-higher")
                })
                .border_1()
                .border_color(accent_rgba(accent, 0x80))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.))
                .font_weight(FontWeight::BOLD)
                .text_color(if props.previewing {
                    rgb(0xFFFFFF)
                } else {
                    color("--text-strong")
                })
                .cursor_pointer()
                .hover(|s| s.opacity(0.88))
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_preview(this, ShareCardAction::TogglePreview, window, cx);
                }))
                .child(play_glyph),
        );

    // Center: metadata header + 32-bar waveform with played accent sweep
    let meta_row = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .min_w_0()
        .child(
            div()
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color("--text-strong"))
                .truncate()
                .child(props.payload.name.clone()),
        )
        .child(
            div()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(color("--background-surface-higher"))
                .text_size(px(11.))
                .text_color(color("--text-muted"))
                .flex_shrink_0()
                .child(duration_label),
        )
        .child(
            div()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(accent_rgba(accent, 0x22))
                .text_size(px(11.))
                .text_color(accent_rgb(accent))
                .flex_shrink_0()
                .child(props.payload.category.clone()),
        );

    let sub_row = div()
        .text_size(px(11.))
        .text_color(color("--text-muted"))
        .truncate()
        .child(format!("Shared by {}", props.author_name));

    let mut waveform = div()
        .w_full()
        .h(px(22.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.));
    for (idx, peak) in bars.into_iter().enumerate() {
        let bar_h = 4.0 + (f32::from(peak) / 255.0) * 18.0;
        let is_played = idx < active_bar_count;
        waveform = waveform.child(
            div()
                .w(px(3.))
                .h(px(bar_h))
                .rounded(px(1.5))
                .bg(if is_played {
                    accent_rgb(accent)
                } else {
                    color("--background-mod-normal")
                }),
        );
    }

    let center_col = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(meta_row)
        .child(sub_row)
        .child(waveform);

    // Right: Save / Saved / Add Copy / Play in Call / Raw toggle
    let mut right_col = div()
        .flex()
        .flex_col()
        .items_end()
        .gap(px(6.))
        .flex_shrink_0();

    if let Some(existing) = saved_id {
        let mut saved_row = div().flex().flex_row().items_center().gap(px(6.)).child(
            div()
                .px(px(8.))
                .py(px(4.))
                .rounded(px(6.))
                .bg(rgba(0x23A5_5929))
                .border_1()
                .border_color(rgba(0x23A5_5980))
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0x57F287))
                .child("Saved ✓"),
        );
        if props.in_call {
            let play_id = existing;
            saved_row = saved_row.child(
                div()
                    .id(SharedString::from(format!(
                        "sb-share-call-{}",
                        props.message_id
                    )))
                    .px(px(7.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .bg(accent_rgb(accent))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.9))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_play_call(
                            this,
                            ShareCardAction::PlayInCall(play_id.clone()),
                            window,
                            cx,
                        );
                    }))
                    .child("Play"),
            );
        }
        right_col = right_col.child(saved_row).child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "sb-share-copy-dup-{}",
                            props.message_id
                        )))
                        .text_size(px(11.))
                        .text_color(color("--text-muted"))
                        .cursor_pointer()
                        .hover(|s| s.text_color(color("--text-strong")))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_add_copy(
                                this,
                                ShareCardAction::AddToLibrary {
                                    allow_duplicate: true,
                                },
                                window,
                                cx,
                            );
                        }))
                        .child("Add Copy"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "sb-share-raw-{}",
                            props.message_id
                        )))
                        .text_size(px(11.))
                        .text_color(color("--text-muted"))
                        .cursor_pointer()
                        .hover(|s| s.text_color(color("--text-strong")))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_toggle_raw(this, ShareCardAction::ToggleRawCode, window, cx);
                        }))
                        .child("</>"),
                ),
        );
    } else {
        right_col = right_col
            .child(
                div()
                    .id(SharedString::from(format!(
                        "sb-share-add-{}",
                        props.message_id
                    )))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(if is_loading {
                        color("--background-surface-higher")
                    } else {
                        accent_rgb(accent)
                    })
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if is_loading {
                        color("--text-muted")
                    } else {
                        rgb(0xFFFFFF)
                    })
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.9))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_add(
                            this,
                            ShareCardAction::AddToLibrary {
                                allow_duplicate: false,
                            },
                            window,
                            cx,
                        );
                    }))
                    .child(if is_loading {
                        "Saving…"
                    } else {
                        "Add to My Soundboard"
                    }),
            )
            .child(
                div()
                    .id(SharedString::from(format!(
                        "sb-share-raw-{}",
                        props.message_id
                    )))
                    .text_size(px(11.))
                    .text_color(color("--text-muted"))
                    .cursor_pointer()
                    .hover(|s| s.text_color(color("--text-strong")))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_toggle_raw(this, ShareCardAction::ToggleRawCode, window, cx);
                    }))
                    .child("</>"),
            );
    }

    main_row = main_row.child(left_col).child(center_col).child(right_col);
    card = card.child(main_row);

    // Optional error banner
    if let ShareCardStatus::Error(err) = &props.status {
        card = card.child(
            div()
                .w_full()
                .px(px(8.))
                .py(px(4.))
                .rounded(px(6.))
                .bg(rgba(0xED42_4524))
                .border_1()
                .border_color(rgba(0xED42_4566))
                .text_size(px(11.))
                .text_color(rgb(0xFF7B7D))
                .child(err.clone()),
        );
    }

    // Optional collapsible raw share token drawer
    if props.raw_code_expanded {
        card = card.child(
            div()
                .w_full()
                .p(px(8.))
                .rounded(px(6.))
                .bg(color("--background-surface-higher"))
                .border_1()
                .border_color(color("--border-subtle"))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.))
                        .text_color(color("--text-muted"))
                        .truncate()
                        .child(props.raw_code.clone()),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "sb-share-copy-raw-{}",
                            props.message_id
                        )))
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(4.))
                        .bg(color("--background-mod-normal"))
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color("--text-strong"))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.88))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_copy_raw(this, ShareCardAction::CopyRawCode, window, cx);
                        }))
                        .child("Copy"),
                ),
        );
    }

    card.into_any_element()
}
