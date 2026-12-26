//! Tactile Stream-Deck sound tile for the Private Soundboard grid.
//! Renders an elevated card with a crisp 2px top accent bar, gentle vertical
//! gradient glow, unobstructed upper 1-click play surface, optional real
//! 32-bar waveform synced to playback progress, active `LIVE`/`LOADING`/`■ Stop`
//! badges, and a separated always-visible bottom action strip with tooltips.

use crate::soundboard::contract::{
    PrivateSoundEntry, SoundboardPlaybackSnapshot, SoundboardUiAction, format_duration_ms,
};
use crate::ui::{color, icon};
use gpui::{
    AnyElement, BoxShadow, Context, FontWeight, IntoElement, MouseButton, Render, Rgba,
    SharedString, Window, div, linear_color_stop, linear_gradient, point, prelude::*, px, rgba,
};

/// Number of vertical bars drawn in the real waveform strip.
const MINI_WAVEFORM_BARS: usize = 32;
/// Card height in pixels for consistent 3-column studio rhythm.
const TILE_HEIGHT: f32 = 128.;

/// Truncates a label cleanly to at most `max_chars` characters with an ellipsis.
fn truncate_title(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let prefix: String = trimmed.chars().take(keep).collect();
    format!("{}…", prefix.trim_end())
}

/// Builds a `gpui::Rgba` from a `0xRRGGBB` accent color and an 8-bit alpha channel.
#[inline]
pub(super) fn accent_rgba(rgb: u32, alpha: u8) -> Rgba {
    rgba(((rgb & 0x00FF_FFFF) << 8) | u32::from(alpha))
}

/// Dark rounded tooltip pill reused across soundboard tile action buttons.
pub(super) struct ActionTooltip(pub &'static str);

impl Render for ActionTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(6.))
            .bg(rgba(0x1112_14F2))
            .border_1()
            .border_color(rgba(0xFFFF_FF1A))
            .text_size(px(11.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(gpui::white())
            .shadow_sm()
            .child(self.0)
    }
}

/// Dark rounded tooltip pill supporting dynamic full titles.
pub(super) struct DynamicTooltip(pub SharedString);

impl Render for DynamicTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(320.))
            .px(px(8.))
            .py(px(4.))
            .rounded(px(6.))
            .bg(rgba(0x1112_14F2))
            .border_1()
            .border_color(rgba(0xFFFF_FF1A))
            .text_size(px(11.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(gpui::white())
            .shadow_sm()
            .child(self.0.clone())
    }
}

/// Renders one compact `JOIN` or `LEAVE` assignment badge, visually muted when Off.
pub(super) fn render_call_event_badge(label: &'static str, enabled: bool) -> AnyElement {
    let (bg, border, fg) = if !enabled {
        (rgba(0xFFFF_FF10), rgba(0xFFFF_FF24), rgba(0xB5BA_C1AA))
    } else if label == "JOIN" {
        (rgba(0x3BA5_5D38), rgba(0x57F2_8799), rgba(0x57F2_87FF))
    } else {
        (rgba(0xED42_4538), rgba(0xED42_4599), rgba(0xFF9E_9FFF))
    };
    div()
        .px(px(4.5))
        .py(px(1.))
        .rounded(px(4.))
        .flex_shrink_0()
        .whitespace_nowrap()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(8.5))
        .font_weight(FontWeight::BOLD)
        .text_color(fg)
        .child(label)
        .into_any_element()
}

/// Computes high-contrast waveform bar color across warm and dark accent colors.
pub(super) fn waveform_bar_color(accent: u32, is_playing: bool, is_loading: bool, played: bool) -> Rgba {
    let r = ((accent >> 16) & 0xFF) as f32 / 255.0;
    let g = ((accent >> 8) & 0xFF) as f32 / 255.0;
    let b = (accent & 0xFF) as f32 / 255.0;
    let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    // Slightly brighten dark accents so bars stay readable on dark cards.
    let lift = if lum < 0.35 { 0.32 } else { 0.0 };
    let boost = |c: f32| ((c + (1.0 - c) * lift) * 255.0).round().clamp(0.0, 255.0) as u32;
    let lifted = (boost(r) << 16) | (boost(g) << 8) | boost(b);
    if is_playing && !is_loading && played {
        accent_rgba(lifted, 0xEE)
    } else if is_playing {
        accent_rgba(lifted, 0x5C)
    } else {
        accent_rgba(lifted, 0x42)
    }
}

/// Downsamples real `peaks` into `target_bars` normalized amplitudes (`0.10..=1.0`).
/// Returns an empty vector when no waveform peaks are available yet.
fn mini_waveform_levels(peaks: &[u8], target_bars: usize) -> Vec<f32> {
    if target_bars == 0 || peaks.is_empty() {
        return Vec::new();
    }
    let src_len = peaks.len();
    (0..target_bars)
        .map(|i| {
            let start = (i * src_len) / target_bars;
            let end = (((i + 1) * src_len) / target_bars)
                .max(start + 1)
                .min(src_len);
            let peak = peaks[start..end].iter().copied().max().unwrap_or(0);
            (f32::from(peak) / 255.0).clamp(0.10, 1.0)
        })
        .collect()
}

/// Renders one always-visible `28×28` icon action button inside the bottom strip.
fn render_strip_button<V: 'static>(
    id: impl Into<SharedString>,
    svg_icon: AnyElement,
    tooltip_label: &'static str,
    active: bool,
    hover_bg: Rgba,
    on_click: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    div()
        .id(id.into())
        .flex()
        .items_center()
        .justify_center()
        .w(px(28.))
        .h(px(28.))
        .rounded(px(7.))
        .flex_shrink_0()
        .bg(if active {
            accent_rgba(0xFEE75C, 0x1F)
        } else {
            rgba(0x0000_0000)
        })
        .border_1()
        .border_color(if active {
            accent_rgba(0xFEE75C, 0x55)
        } else {
            rgba(0x0000_0000)
        })
        .cursor_pointer()
        .hover(move |style| style.bg(hover_bg).border_color(hover_bg))
        .tooltip(move |_, cx| cx.new(|_| ActionTooltip(tooltip_label)).into())
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            on_click(this, window, cx);
        }))
        .child(svg_icon)
        .into_any_element()
}

/// Renders a single Private Soundboard Stream-Deck card tile.
///
/// Clicking anywhere on the upper play surface emits `PlayInCall(id)` (or
/// `StopSound(id)` when already playing). Right-clicking emits
/// `OpenContextMenu { id, position }`. The separated bottom action strip emits
/// `PreviewLocal`, `OpenSharePicker`, `OpenEditor`, and `ToggleFavorite`.
pub(in crate::ui) fn render_sound_tile<V: 'static>(
    entry: &PrivateSoundEntry,
    snapshot: &SoundboardPlaybackSnapshot,
    in_call: bool,
    hotkey_label: Option<&str>,
    call_badges: (Option<bool>, Option<bool>),
    on_action: impl Fn(&mut V, SoundboardUiAction, &mut Window, &mut Context<V>) + Clone + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let id = entry.id.clone();
    let accent = entry.accent_color & 0x00FF_FFFF;
    let accent = if accent == 0 { 0x5865F2 } else { accent };
    let progress = snapshot.progress_of(&entry.id);
    let is_loading = snapshot.is_loading(&entry.id);
    let is_playing = progress.is_some() || is_loading;
    let levels = mini_waveform_levels(&entry.waveform_peaks, MINI_WAVEFORM_BARS);

    let card_bg = if is_playing {
        accent_rgba(accent, 0x22)
    } else {
        color("--background-base-low")
    };
    let card_hover_bg = if is_playing {
        accent_rgba(accent, 0x30)
    } else {
        accent_rgba(accent, 0x16)
    };
    let card_border = if is_playing {
        accent_rgba(accent, 0xEE)
    } else {
        rgba(0xFFFF_FF14)
    };

    let emoji_text = entry.emoji.as_deref().unwrap_or("🔊").to_owned();
    let duration_text = format_duration_ms(entry.effective_duration_ms());

    let on_play = on_action.clone();
    let id_play = id.clone();
    let on_menu = on_action.clone();
    let id_menu = id.clone();
    let on_preview = on_action.clone();
    let id_preview = id.clone();
    let on_share = on_action.clone();
    let id_share = id.clone();
    let on_edit = on_action.clone();
    let id_edit = id.clone();
    let on_star = on_action;
    let id_star = id.clone();

    let mut card = div()
        .id(SharedString::from(format!("psb-card-{id}")))
        .relative()
        .flex()
        .flex_col()
        .w_full()
        .h(px(TILE_HEIGHT))
        .rounded(px(11.))
        .bg(card_bg)
        .border_1()
        .border_color(card_border)
        .hover(move |style| style.border_color(accent_rgba(accent, 0x99)))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                on_menu(
                    this,
                    SoundboardUiAction::OpenContextMenu {
                        id: id_menu.clone(),
                        position: (f32::from(event.position.x), f32::from(event.position.y)),
                    },
                    window,
                    cx,
                );
            }),
        );

    if is_playing {
        card = card.shadow(vec![BoxShadow {
            color: accent_rgba(accent, 0x55).into(),
            offset: point(px(0.), px(0.)),
            blur_radius: px(14.),
            spread_radius: px(0.),
            inset: false,
        }]);
    }

    // Subtle accent tint sweep across the play surface while playing.
    let tint_sweep = progress.map(|p| {
        div()
            .absolute()
            .left(px(0.))
            .top(px(0.))
            .bottom(px(0.))
            .w(gpui::relative(p.clamp(0.0, 1.0)))
            .rounded_tl(px(10.))
            .bg(accent_rgba(accent, 0x1A))
    });

    // Real 32-bar waveform along the lower play surface, or a quiet baseline when empty.
    let played_ratio = progress.unwrap_or(0.0);
    let waveform_bg = if levels.is_empty() {
        div()
            .absolute()
            .left(px(10.))
            .right(px(10.))
            .bottom(px(6.))
            .h(px(1.))
            .rounded(px(1.))
            .bg(if is_playing {
                accent_rgba(accent, 0x44)
            } else {
                rgba(0xFFFF_FF10)
            })
            .into_any_element()
    } else {
        div()
            .absolute()
            .left(px(10.))
            .right(px(10.))
            .bottom(px(4.))
            .h(px(20.))
            .flex()
            .flex_row()
            .items_end()
            .justify_between()
            .gap(px(1.5))
            .children(levels.into_iter().enumerate().map(|(idx, level)| {
                let bar_ratio = (idx as f32 + 0.5) / MINI_WAVEFORM_BARS as f32;
                let bar_color = waveform_bar_color(
                    accent,
                    is_playing,
                    is_loading,
                    bar_ratio <= played_ratio,
                );
                let bar_h = (level * 18.).max(2.);
                div().flex_1().h(px(bar_h)).rounded(px(1.5)).bg(bar_color)
            }))
            .into_any_element()
    };

    // Built-in thin 3px live progress bar along the bottom edge of the playing pad.
    let progress_bar = progress.map(|p| {
        div()
            .absolute()
            .left(px(0.))
            .bottom(px(0.))
            .h(px(3.))
            .w(gpui::relative(p.clamp(0.0, 1.0)))
            .bg(accent_rgba(accent, 0xFF))
    });

    // Top row: tinted emoji pill + duration chip + optional keycap/loop + active state pills.
    let mut top_left = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.))
        .min_w_0()
        .flex_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .w(px(24.))
                .h(px(24.))
                .rounded(px(6.))
                .flex_shrink_0()
                .bg(accent_rgba(accent, 0x22))
                .text_size(px(13.5))
                .line_height(px(16.))
                .child(emoji_text),
        )
        .child(
            div()
                .px(px(5.))
                .py(px(1.5))
                .rounded(px(4.))
                .flex_shrink_0()
                .bg(rgba(0x0000_0048))
                .text_size(px(9.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color("--text-muted"))
                .child(duration_text),
        );

    if let Some(hk) = hotkey_label.filter(|s| !s.is_empty()) {
        top_left = top_left.child(
            div()
                .min_w_0()
                .px(px(5.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(accent_rgba(accent, 0x26))
                .border_1()
                .border_b_2()
                .border_color(accent_rgba(accent, 0x66))
                .text_size(px(9.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color("--text-strong"))
                .whitespace_nowrap()
                .child(truncate_title(hk, 12)),
        );
    }

    if entry.loop_enabled {
        top_left = top_left.child(
            div()
                .px(px(3.5))
                .py(px(1.))
                .rounded(px(4.))
                .flex_shrink_0()
                .bg(rgba(0x0000_0048))
                .text_size(px(10.))
                .text_color(accent_rgba(accent, 0xEE))
                .child("↻"),
        );
    }

    let top_row = div()
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(4.))
        .w_full()
        .min_w_0()
        .child(top_left)
        .when(is_loading, |this| {
            this.child(
                div()
                    .px(px(5.))
                    .py(px(1.5))
                    .rounded(px(4.))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .bg(accent_rgba(0xFAA61A, 0xCC))
                    .text_size(px(9.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(gpui::white())
                    .child("LOADING"),
            )
        })
        .when(!is_loading && is_playing, |this| {
            this.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(3.))
                    .flex_shrink_0()
                    .child(
                        div()
                            .px(px(4.5))
                            .py(px(1.5))
                            .rounded(px(4.))
                            .whitespace_nowrap()
                            .bg(accent_rgba(accent, 0xDD))
                            .text_size(px(9.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(gpui::white())
                            .child("LIVE"),
                    )
                    .child(
                        div()
                            .px(px(4.5))
                            .py(px(1.5))
                            .rounded(px(4.))
                            .whitespace_nowrap()
                            .bg(rgba(0xED42_45FF))
                            .text_size(px(9.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(gpui::white())
                            .child("■ Stop"),
                    ),
            )
        })
        .when(!is_playing && !in_call, |this| {
            this.child(div().flex().items_center().flex_shrink_0().child(icon(
                "sb_speaker",
                11.,
                "--text-muted",
            )))
        });

    let has_call_badges = call_badges.0.is_some() || call_badges.1.is_some();
    let badge_row = has_call_badges.then(|| {
        div()
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .flex_shrink_0()
            .when_some(call_badges.0, |this, on| {
                this.child(render_call_event_badge("JOIN", on))
            })
            .when_some(call_badges.1, |this, on| {
                this.child(render_call_event_badge("LEAVE", on))
            })
    });

    // Middle: consistent 2-line truncated title with full-title tooltip.
    let full_title: SharedString = entry.name.clone().into();
    let title_row = div()
        .id(SharedString::from(format!("psb-title-{id}")))
        .relative()
        .w_full()
        .min_w_0()
        .h(px(32.))
        .overflow_hidden()
        .line_height(px(15.5))
        .text_size(px(12.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(if in_call || is_playing {
            color("--text-strong")
        } else {
            color("--text-default")
        })
        .tooltip(move |_, cx| cx.new(|_| DynamicTooltip(full_title.clone())).into())
        .child(truncate_title(&entry.name, 38));

    // Upper unobstructed 1-click play surface.
    let play_surface = div()
        .id(SharedString::from(format!("psb-play-{id}")))
        .relative()
        .flex()
        .flex_col()
        .justify_start()
        .gap(px(4.))
        .flex_1()
        .min_h_0()
        .w_full()
        .px(px(10.))
        .pt(px(6.))
        .pb(px(6.))
        .rounded_t(px(10.))
        .border_t_2()
        .border_color(accent_rgba(accent, 0xCC))
        .bg(linear_gradient(
            180.,
            linear_color_stop(accent_rgba(accent, 0x1C), 0.),
            linear_color_stop(rgba(0x0000_0000), 0.58),
        ))
        .cursor_pointer()
        .hover(move |style| style.bg(card_hover_bg))
        .on_click(cx.listener(move |this, _, window, cx| {
            let action = if is_playing {
                SoundboardUiAction::StopSound(id_play.clone())
            } else {
                SoundboardUiAction::PlayInCall(id_play.clone())
            };
            on_play(this, action, window, cx);
        }))
        .when_some(tint_sweep, |this, sweep| this.child(sweep))
        .child(waveform_bg)
        .child(top_row)
        .when_some(badge_row, |this, row| this.child(row))
        .child(title_row)
        .when_some(progress_bar, |this, bar| this.child(bar));

    // Separated bottom action strip: 4 generous 28x28 SVG icon buttons with tooltips.
    let star_icon = if entry.favorite {
        icon("sb_star", 14., "--text-feedback-warning").into_any_element()
    } else {
        icon("clips_star_outline", 14., "--text-muted").into_any_element()
    };
    let star_tooltip = if entry.favorite {
        "Remove favorite"
    } else {
        "Favorite"
    };

    let action_strip = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_none()
        .w_full()
        .h(px(32.))
        .gap(px(4.))
        .px(px(8.))
        .rounded_b(px(10.))
        .bg(rgba(0x0000_0028))
        .border_t_1()
        .border_color(rgba(0xFFFF_FF12))
        .child(render_strip_button(
            format!("psb-prev-{id}"),
            icon("headphones", 14., "--text-default").into_any_element(),
            "Preview locally",
            false,
            accent_rgba(accent, 0x38),
            move |this, window, cx| {
                on_preview(
                    this,
                    SoundboardUiAction::PreviewLocal(id_preview.clone()),
                    window,
                    cx,
                );
            },
            cx,
        ))
        .child(render_strip_button(
            format!("psb-share-{id}"),
            icon("clips_share", 14., "--text-default").into_any_element(),
            "Share to chat",
            false,
            accent_rgba(accent, 0x38),
            move |this, window, cx| {
                on_share(
                    this,
                    SoundboardUiAction::OpenSharePicker(id_share.clone()),
                    window,
                    cx,
                );
            },
            cx,
        ))
        .child(render_strip_button(
            format!("psb-edit-{id}"),
            icon("sound_edit", 14., "--text-default").into_any_element(),
            "Edit & trim",
            false,
            accent_rgba(accent, 0x38),
            move |this, window, cx| {
                on_edit(
                    this,
                    SoundboardUiAction::OpenEditor(id_edit.clone()),
                    window,
                    cx,
                );
            },
            cx,
        ))
        .child(render_strip_button(
            format!("psb-star-{id}"),
            star_icon,
            star_tooltip,
            entry.favorite,
            accent_rgba(0xFEE75C, 0x2E),
            move |this, window, cx| {
                on_star(
                    this,
                    SoundboardUiAction::ToggleFavorite(id_star.clone()),
                    window,
                    cx,
                );
            },
            cx,
        ));

    card.child(play_surface)
        .child(action_strip)
        .into_any_element()
}
