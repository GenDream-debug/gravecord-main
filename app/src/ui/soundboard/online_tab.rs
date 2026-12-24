//! Unified Online Soundboard browser tab for the Soundboard popout.
//! Features a sleek search bar, quick category pills, shimmer loading skeletons,
//! inline retry error cards, 1-click live playback, local preview with tooltips,
//! and 1-click Save to Library with duplicate detection.

use super::tile::{ActionTooltip, DynamicTooltip, accent_rgba, render_call_event_badge};
use crate::editor::Editor;
use crate::soundboard::contract::{
    CallEventSlotKind, CallEventSounds, ONLINE_CATEGORIES, OnlineSoundItem,
    SoundboardPlaybackSnapshot, SoundboardUiAction, format_duration_ms,
};
use crate::ui::{color, icon};
use gpui::{
    AnyElement, BoxShadow, Context, Entity, FontWeight, IntoElement, MouseButton, ScrollHandle,
    SharedString, Window, div, linear_color_stop, linear_gradient, point, prelude::*, px, rgba,
};
use std::collections::HashSet;

/// Card height matching the Stream-Deck 3-column grid rhythm.
const TILE_HEIGHT: f32 = 128.;

/// Props passed to [`render_online_tab`].
pub struct OnlineTabProps<'a> {
    pub query: &'a str,
    pub search_editor: Entity<Editor>,
    pub selected_category: &'a str,
    pub items: &'a [OnlineSoundItem],
    pub loading: bool,
    pub loading_more: bool,
    pub has_more: bool,
    pub error: Option<&'a str>,
    pub saved_fingerprints: &'a HashSet<String>,
    pub saving_ids: &'a HashSet<String>,
    pub snapshot: &'a SoundboardPlaybackSnapshot,
    pub in_call: bool,
    pub scroll: ScrollHandle,
    pub call_events: &'a CallEventSounds,
    pub call_event_loading: [bool; 2],
    pub call_event_error: [&'a Option<String>; 2],
}

/// Formats play counts compactly (e.g. `12400 -> "12.4K"`, `420 -> "420"`).
fn format_plays(plays: u64) -> String {
    if plays >= 1_000_000 {
        format!("{:.1}M plays", plays as f64 / 1_000_000.0)
    } else if plays >= 1_000 {
        format!("{:.1}K plays", plays as f64 / 1_000.0)
    } else {
        format!("{plays} plays")
    }
}

/// Truncates a title string cleanly to at most `max_chars` characters with an ellipsis.
fn truncate_title(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let prefix: String = trimmed.chars().take(keep).collect();
    format!("{}…", prefix.trim_end())
}

/// Renders one skeleton shimmer card matching the Stream-Deck online card geometry.
fn render_skeleton_tile(idx: usize) -> AnyElement {
    let shimmer = if idx % 2 == 0 {
        rgba(0xFFFF_FF12)
    } else {
        rgba(0xFFFF_FF0C)
    };
    div()
        .relative()
        .flex()
        .flex_col()
        .w_full()
        .h(px(TILE_HEIGHT))
        .rounded(px(11.))
        .bg(color("--background-base-low"))
        .border_1()
        .border_color(rgba(0xFFFF_FF14))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .flex_1()
                .min_h_0()
                .px(px(10.))
                .pt(px(10.))
                .pb(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(shimmer))
                        .child(div().w(px(36.)).h(px(12.)).rounded(px(4.)).bg(shimmer)),
                )
                .child(div().w_full().h(px(12.)).rounded(px(4.)).bg(shimmer))
                .child(div().w(px(72.)).h(px(12.)).rounded(px(4.)).bg(shimmer)),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_none()
                .h(px(34.))
                .px(px(6.))
                .rounded_b(px(10.))
                .bg(rgba(0x0000_0028))
                .border_t_1()
                .border_color(rgba(0xFFFF_FF10))
                .child(div().w(px(28.)).h(px(22.)).rounded(px(6.)).bg(shimmer))
                .child(div().w(px(58.)).h(px(24.)).rounded(px(6.)).bg(shimmer)),
        )
        .into_any_element()
}

/// Renders one elevated Stream-Deck Online Soundboard tile with unobstructed upper
/// play surface and separated bottom action strip.
fn render_online_tile<V: 'static>(
    item: &OnlineSoundItem,
    is_saved: bool,
    is_saving: bool,
    call_badges: (Option<bool>, Option<bool>),
    snapshot: &SoundboardPlaybackSnapshot,
    in_call: bool,
    on_action: impl Fn(&mut V, SoundboardUiAction, &mut Window, &mut Context<V>) + Clone + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let accent = item.accent_color & 0x00FF_FFFF;
    let accent = if accent == 0 { 0x5865F2 } else { accent };
    let progress = snapshot.progress_of(&item.id);
    let is_loading = snapshot.is_loading(&item.id);
    let is_playing = progress.is_some() || is_loading;
    let group_name = SharedString::from(format!("psb-onl-grp-{}", item.id));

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

    let item_play = item.clone();
    let item_preview = item.clone();
    let item_save = item.clone();
    let item_join = item.clone();
    let item_leave = item.clone();
    let id_stop = item.id.clone();

    let on_play = on_action.clone();
    let on_preview = on_action.clone();
    let on_join = on_action.clone();
    let on_leave = on_action.clone();
    let on_save = on_action;

    let mut card = div()
        .id(SharedString::from(format!("psb-onl-card-{}", item.id)))
        .relative()
        .flex()
        .flex_col()
        .w_full()
        .h(px(TILE_HEIGHT))
        .rounded(px(11.))
        .bg(card_bg)
        .border_1()
        .border_color(card_border)
        .hover(move |style| style.border_color(accent_rgba(accent, 0x99)));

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

    // Built-in thin 3px live progress bar along the bottom edge of the play surface.
    let progress_bar = progress.map(|p| {
        div()
            .absolute()
            .left(px(0.))
            .bottom(px(0.))
            .h(px(3.))
            .w(gpui::relative(p.clamp(0.0, 1.0)))
            .bg(accent_rgba(accent, 0xFF))
    });

    let duration_chip = item.duration_ms.filter(|&d| d > 0).map(format_duration_ms);
    let meta_chip = duration_chip.or_else(|| item.plays.filter(|&p| p > 0).map(format_plays));

    // Upper unobstructed 1-click play surface with hover play affordance.
    let play_surface = div()
        .id(SharedString::from(format!("psb-onl-play-{}", item.id)))
        .group(group_name.clone())
        .relative()
        .flex()
        .flex_col()
        .justify_start()
        .gap(px(6.))
        .flex_1()
        .min_h_0()
        .w_full()
        .px(px(10.))
        .pt(px(9.))
        .pb(px(10.))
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
                SoundboardUiAction::StopSound(id_stop.clone())
            } else {
                SoundboardUiAction::OnlinePlayInCall(item_play.clone())
            };
            on_play(this, action, window, cx);
        }))
        .when_some(tint_sweep, |this, sweep| this.child(sweep))
        .child(
            // Top micro-row: 7px colored dot + optional duration/plays chip + hover play or active pills.
            div()
                .relative()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(4.))
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .w(px(7.))
                                .h(px(7.))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(accent_rgba(accent, 0xEE)),
                        )
                        .when_some(meta_chip, |this, text| {
                            this.child(
                                div()
                                    .px(px(5.))
                                    .py(px(1.5))
                                    .rounded(px(4.))
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .bg(rgba(0x0000_0048))
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color("--text-muted"))
                                    .child(text),
                            )
                        }),
                )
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
                .when(!is_playing, |this| {
                    let join_active = call_badges.0.is_some();
                    let leave_active = call_badges.1.is_some();
                    this.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(3.))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id(SharedString::from(format!("psb-onl-set-join-{}", item.id)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(22.))
                                    .h(px(22.))
                                    .rounded(px(5.))
                                    .cursor_pointer()
                                    .bg(if join_active {
                                        rgba(0x3BA5_5D38)
                                    } else {
                                        rgba(0x0000_0040)
                                    })
                                    .border_1()
                                    .border_color(if join_active {
                                        rgba(0x57F2_87AA)
                                    } else {
                                        rgba(0xFFFF_FF18)
                                    })
                                    .hover(|s| s.bg(rgba(0x3BA5_5D66)))
                                    .tooltip(|_, cx| {
                                        cx.new(|_| ActionTooltip("Set as Join Call sound")).into()
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        on_join(
                                            this,
                                            SoundboardUiAction::SetCallEventFromOnline {
                                                slot: CallEventSlotKind::Join,
                                                item: item_join.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child(icon(
                                        "overlay_phone_call",
                                        12.,
                                        if join_active {
                                            "--text-feedback-positive"
                                        } else {
                                            "--text-default"
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("psb-onl-set-leave-{}", item.id)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(22.))
                                    .h(px(22.))
                                    .rounded(px(5.))
                                    .cursor_pointer()
                                    .bg(if leave_active {
                                        rgba(0xED42_4538)
                                    } else {
                                        rgba(0x0000_0040)
                                    })
                                    .border_1()
                                    .border_color(if leave_active {
                                        rgba(0xED42_45AA)
                                    } else {
                                        rgba(0xFFFF_FF18)
                                    })
                                    .hover(|s| s.bg(rgba(0xED42_4566)))
                                    .tooltip(|_, cx| {
                                        cx.new(|_| ActionTooltip("Set as Leave Call sound")).into()
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        on_leave(
                                            this,
                                            SoundboardUiAction::SetCallEventFromOnline {
                                                slot: CallEventSlotKind::Leave,
                                                item: item_leave.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child(icon(
                                        "voice_disconnect",
                                        12.,
                                        if leave_active {
                                            "--text-feedback-critical"
                                        } else {
                                            "--text-default"
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(18.))
                                    .h(px(18.))
                                    .rounded_full()
                                    .bg(accent_rgba(accent, 0x38))
                                    .border_1()
                                    .border_color(accent_rgba(accent, 0x88))
                                    .opacity(0.)
                                    .group_hover(group_name, |s| s.opacity(1.))
                                    .child(icon("sb_play", 10., "--text-strong")),
                            ),
                    )
                }),
        )
        .when(call_badges.0.is_some() || call_badges.1.is_some(), |this| {
            this.child(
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
                    }),
            )
        })
        .child({
            let full_title: SharedString = item.title.clone().into();
            // Clean 2-line truncated title with full-title tooltip.
            div()
                .id(SharedString::from(format!("psb-onl-title-{}", item.id)))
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
                .child(truncate_title(&item.title, 38))
        })
        .when_some(progress_bar, |this, bar| this.child(bar));

    // Separated bottom action strip: Local preview + Save / Saving / Saved.
    let save_label = if is_saved {
        "Saved ✓"
    } else if is_saving {
        "Saving…"
    } else {
        "+ Save"
    };
    let save_interactive = !is_saved && !is_saving;

    let action_strip = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(4.))
        .flex_none()
        .w_full()
        .h(px(34.))
        .px(px(6.))
        .rounded_b(px(10.))
        .bg(rgba(0x0000_0028))
        .border_t_1()
        .border_color(rgba(0xFFFF_FF12))
        .child(
            div()
                .id(SharedString::from(format!("psb-onl-prev-{}", item.id)))
                .flex()
                .items_center()
                .justify_center()
                .w(px(28.))
                .h(px(28.))
                .rounded(px(7.))
                .flex_shrink_0()
                .cursor_pointer()
                .hover(move |style| style.bg(accent_rgba(accent, 0x38)))
                .tooltip(|_, cx| cx.new(|_| ActionTooltip("Preview locally")).into())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    on_preview(
                        this,
                        SoundboardUiAction::OnlinePreviewLocal(item_preview.clone()),
                        window,
                        cx,
                    );
                }))
                .child(icon("headphones", 14., "--text-default")),
        )
        .child(
            div()
                .id(SharedString::from(format!("psb-onl-save-{}", item.id)))
                .flex()
                .items_center()
                .justify_center()
                .h(px(26.))
                .px(px(11.))
                .rounded(px(7.))
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .bg(if is_saved {
                    rgba(0x3BA5_5D33)
                } else if is_saving {
                    rgba(0x5865_F233)
                } else {
                    rgba(0x5865_F248)
                })
                .border_1()
                .border_color(if is_saved {
                    rgba(0x3BA5_5D88)
                } else if is_saving {
                    rgba(0x5865_F277)
                } else {
                    rgba(0x5865_F299)
                })
                .text_color(if is_saved {
                    rgba(0x57F2_87FF)
                } else {
                    rgba(0xFFFF_FFFF)
                })
                .when(save_interactive, |this| {
                    this.cursor_pointer()
                        .hover(|style| style.bg(rgba(0x5865_F288)))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    if save_interactive {
                        on_save(
                            this,
                            SoundboardUiAction::OnlineSaveToLibrary(item_save.clone()),
                            window,
                            cx,
                        );
                    }
                }))
                .child(save_label),
        );

    card.child(play_surface)
        .child(action_strip)
        .into_any_element()
}

/// Renders the unified Online Soundboard browser tab.
pub(in crate::ui) fn render_online_tab<V: 'static>(
    props: OnlineTabProps<'_>,
    on_action: impl Fn(&mut V, SoundboardUiAction, &mut Window, &mut Context<V>) + Clone + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let OnlineTabProps {
        query,
        search_editor,
        selected_category,
        items,
        loading,
        loading_more,
        has_more,
        error,
        saved_fingerprints,
        saving_ids,
        snapshot,
        in_call,
        scroll,
        call_events,
        call_event_loading,
        call_event_error,
    } = props;

    // Sleek full-width search bar with icon, optional inline Searching pill, and clear button.
    let on_clear_search = on_action.clone();
    let search_row = div()
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .min_w_0()
        .max_w_full()
        .overflow_hidden()
        .px(px(12.))
        .pt(px(10.))
        .flex_none()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .w_full()
                .min_w_0()
                .h(px(34.))
                .px(px(10.))
                .overflow_hidden()
                .rounded(px(9.))
                .bg(color("--background-base-lowest"))
                .border_1()
                .border_color(rgba(0xFFFF_FF14))
                .child(div().flex().items_center().flex_shrink_0().child(icon(
                    "picker_search",
                    15.,
                    "--text-muted",
                )))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .child(search_editor),
                )
                .when(loading && !items.is_empty(), |this| {
                    this.child(
                        div()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(10.))
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .bg(rgba(0x5865_F228))
                            .border_1()
                            .border_color(rgba(0x5865_F255))
                            .text_size(px(10.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color("--text-default"))
                            .child("Searching…"),
                    )
                })
                .when(!query.is_empty(), |this| {
                    this.child(
                        div()
                            .id("psb-onl-search-clear")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(22.))
                            .h(px(22.))
                            .rounded(px(5.))
                            .flex_shrink_0()
                            .cursor_pointer()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(color("--text-muted"))
                            .hover(|style| {
                                style
                                    .bg(color("--interactive-background-hover"))
                                    .text_color(color("--text-strong"))
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                on_clear_search(
                                    this,
                                    SoundboardUiAction::OnlineClearSearch,
                                    window,
                                    cx,
                                );
                            }))
                            .child("×"),
                    )
                }),
        );

    // Clean category chip strip wrapping without layout jump.
    let refresh = on_action.clone();
    let cat_row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .w_full()
        .min_w_0()
        .max_w_full()
        .overflow_hidden()
        .px(px(12.))
        .pt(px(8.))
        .pb(px(8.))
        .flex_none()
        .children(ONLINE_CATEGORIES.iter().map(|&cat| {
            let active = query.trim().is_empty() && selected_category.eq_ignore_ascii_case(cat);
            let on_cat = on_action.clone();
            div()
                .id(SharedString::from(format!("psb-onl-cat-{cat}")))
                .px(px(10.))
                .py(px(4.))
                .rounded(px(12.))
                .cursor_pointer()
                .whitespace_nowrap()
                .border_1()
                .border_color(if active {
                    rgba(0x5865_F2FF)
                } else {
                    rgba(0xFFFF_FF12)
                })
                .bg(if active {
                    rgba(0x5865_F2FF)
                } else {
                    color("--background-mod-subtle")
                })
                .hover(move |style| {
                    style.bg(if active {
                        rgba(0x4752_C4FF)
                    } else {
                        color("--interactive-background-hover")
                    })
                })
                .text_size(px(11.))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if active {
                    gpui::white()
                } else {
                    color("--text-default").into()
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_cat(
                        this,
                        SoundboardUiAction::OnlineSetCategory(cat.to_owned()),
                        window,
                        cx,
                    );
                }))
                .child(cat)
        }))
        .child(
            div()
                .id("online-refresh")
                .cursor_pointer()
                .px(px(6.))
                .text_color(color("--text-muted"))
                .hover(|s| s.text_color(color("--text-default")))
                .on_click(cx.listener(move |this, _, window, cx| {
                    refresh(this, SoundboardUiAction::OnlineRetry, window, cx)
                }))
                .child("↻"),
        );

    // Main scrollable body: skeletons, error card, empty state, or 3-column grid.
    let body_content: AnyElement = if loading && items.is_empty() {
        let mut rows = div().flex().flex_col().gap(px(8.)).w_full();
        for row_idx in 0..3 {
            let mut row = div().flex().flex_row().gap(px(8.)).w_full();
            for col_idx in 0..3 {
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(render_skeleton_tile(row_idx * 3 + col_idx)),
                );
            }
            rows = rows.child(row);
        }
        rows.into_any_element()
    } else if let Some(err_msg) = error.filter(|_| items.is_empty()) {
        let on_retry = on_action.clone();
        div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .w_full()
            .py(px(40.))
            .px(px(20.))
            .rounded(px(12.))
            .border_1()
            .border_color(rgba(0xED42_4566))
            .bg(rgba(0xED42_4518))
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color("--text-strong"))
                    .child("Could not load online sounds"),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(color("--text-muted"))
                    .child(err_msg.to_owned()),
            )
            .child(
                div()
                    .id("psb-onl-retry")
                    .px(px(14.))
                    .py(px(6.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .bg(rgba(0x5865_F2FF))
                    .hover(|style| style.bg(rgba(0x4752_C4FF)))
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(gpui::white())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_retry(this, SoundboardUiAction::OnlineRetry, window, cx);
                    }))
                    .child("Retry"),
            )
            .into_any_element()
    } else if items.is_empty() {
        let hint = if !query.trim().is_empty() {
            "Try a different search term or pick another category."
        } else {
            "No sounds found in this category right now. Try another category."
        };
        div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .w_full()
            .py(px(48.))
            .px(px(20.))
            .rounded(px(12.))
            .border_1()
            .border_dashed()
            .border_color(color("--border-subtle"))
            .bg(color("--background-base-low"))
            .child(icon("voice_soundboard", 28., "--text-muted"))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color("--text-strong"))
                    .child("No online sounds found"),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(color("--text-muted"))
                    .child(hint),
            )
            .into_any_element()
    } else {
        let mut col = div().flex().flex_col().gap(px(8.)).w_full();
        for chunk in items.chunks(3) {
            let mut row = div().flex().flex_row().gap(px(8.)).w_full();
            for item in chunk {
                let is_saved = saved_fingerprints.contains(&item.fingerprint());
                let is_saving = saving_ids.contains(&item.id);
                let badges = call_events.badges_for_identity(&item.fingerprint());
                row = row.child(div().flex_1().min_w_0().child(render_online_tile(
                    item,
                    is_saved,
                    is_saving,
                    badges,
                    snapshot,
                    in_call,
                    on_action.clone(),
                    cx,
                )));
            }
            for _ in chunk.len()..3 {
                row = row.child(div().flex_1().min_w_0());
            }
            col = col.child(row);
        }

        if let Some(err_msg) = error {
            let on_retry = on_action.clone();
            col = col.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .p(px(8.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgba(0xED42_4566))
                    .bg(rgba(0xED42_4518))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(11.))
                            .text_color(color("--text-default"))
                            .child(err_msg.to_owned()),
                    )
                    .child(
                        div()
                            .id("psb-onl-inline-retry")
                            .px(px(10.))
                            .py(px(4.))
                            .rounded(px(6.))
                            .flex_shrink_0()
                            .cursor_pointer()
                            .bg(rgba(0x5865_F2FF))
                            .hover(|style| style.bg(rgba(0x4752_C4FF)))
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(gpui::white())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_retry(this, SoundboardUiAction::OnlineRetry, window, cx);
                            }))
                            .child("Retry"),
                    ),
            );
        }

        if has_more {
            let on_more = on_action.clone();
            col = col.child(
                div()
                    .flex()
                    .justify_center()
                    .w_full()
                    .pt(px(4.))
                    .pb(px(4.))
                    .child(
                        div()
                            .id("psb-onl-load-more")
                            .px(px(18.))
                            .py(px(7.))
                            .rounded(px(8.))
                            .bg(color("--background-mod-subtle"))
                            .border_1()
                            .border_color(rgba(0xFFFF_FF14))
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color("--text-strong"))
                            .when(!loading_more, |this| {
                                this.cursor_pointer().hover(|style| {
                                    style.bg(color("--interactive-background-hover"))
                                })
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if !loading_more {
                                    on_more(this, SoundboardUiAction::OnlineLoadMore, window, cx);
                                }
                            }))
                            .child(if loading_more {
                                "Loading…"
                            } else {
                                "Load More"
                            }),
                    ),
            );
        }

        col.into_any_element()
    };

    let scroll_body = div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .border_t_1()
        .border_color(color("--border-subtle"))
        .child(
            div()
                .id("psb-onl-scroll")
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .track_scroll(&scroll)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .w_full()
                        .pl(px(12.))
                        .pr(px(20.))
                        .pt(px(10.))
                        .pb(px(14.))
                        .child(body_content),
                ),
        )
        .child(crate::ui::settings::auto_scrollbar(scroll));

    // Compact Call Sounds strip pinned directly above the scrollable results grid.
    let render_slot_row = |slot_kind: CallEventSlotKind,
                           cx: &mut Context<V>|
     -> AnyElement {
        let idx = slot_kind.index();
        let cfg = call_events.slot(slot_kind);
        let assigned = cfg.is_assigned();
        let enabled = cfg.enabled && assigned;
        let loading_slot = call_event_loading[idx];
        let error_slot = call_event_error[idx].clone();
        let title_text = if loading_slot {
            "Loading…".to_owned()
        } else if assigned {
            if cfg.title.trim().is_empty() {
                "Assigned sound".to_owned()
            } else {
                cfg.title.clone()
            }
        } else {
            "None".to_owned()
        };
        let title_tip: SharedString = if let Some(err) = &error_slot {
            err.clone().into()
        } else if assigned {
            title_text.clone().into()
        } else {
            "Use the card icons or right-click a sound to assign".into()
        };
        let on_toggle = on_action.clone();
        let on_prev = on_action.clone();
        let on_clear = on_action.clone();
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .w_full()
            .min_w_0()
            .h(px(24.))
            .child(
                div()
                    .w(px(68.))
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color("--text-default"))
                    .child(slot_kind.label()),
            )
            .child(
                div()
                    .id(SharedString::from(format!("psb-ce-toggle-{}", slot_kind.key())))
                    .px(px(7.))
                    .py(px(2.))
                    .rounded(px(8.))
                    .flex_shrink_0()
                    .text_size(px(10.))
                    .font_weight(FontWeight::BOLD)
                    .bg(if enabled {
                        rgba(0x3BA5_5D44)
                    } else {
                        color("--background-mod-subtle")
                    })
                    .border_1()
                    .border_color(if enabled {
                        rgba(0x57F2_87AA)
                    } else {
                        rgba(0xFFFF_FF18)
                    })
                    .text_color(if enabled {
                        rgba(0x57F2_87FF)
                    } else if assigned {
                        color("--text-default")
                    } else {
                        color("--text-muted")
                    })
                    .when(assigned, |this| {
                        this.cursor_pointer()
                            .hover(|s| s.bg(color("--interactive-background-hover")))
                    })
                    .when(!assigned, |this| {
                        this.opacity(0.5).tooltip(|_, cx| {
                            cx.new(|_| ActionTooltip("Assign a sound first")).into()
                        })
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if assigned {
                            on_toggle(
                                this,
                                SoundboardUiAction::ToggleCallEvent { slot: slot_kind },
                                window,
                                cx,
                            );
                        }
                    }))
                    .child(if enabled { "On" } else { "Off" }),
            )
            .child(
                div()
                    .id(SharedString::from(format!("psb-ce-title-{}", slot_kind.key())))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(11.))
                    .text_color(if error_slot.is_some() {
                        rgba(0xFF9E_9FFF).into()
                    } else if assigned {
                        color("--text-default")
                    } else {
                        color("--text-muted")
                    })
                    .tooltip(move |_, cx| cx.new(|_| DynamicTooltip(title_tip.clone())).into())
                    .child(title_text),
            )
            .child(
                div()
                    .id(SharedString::from(format!("psb-ce-prev-{}", slot_kind.key())))
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(6.))
                    .flex_shrink_0()
                    .bg(color("--background-mod-subtle"))
                    .border_1()
                    .border_color(rgba(0xFFFF_FF14))
                    .text_size(px(10.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if assigned && !loading_slot {
                        color("--text-default")
                    } else {
                        color("--text-muted")
                    })
                    .when(assigned && !loading_slot, |this| {
                        this.cursor_pointer()
                            .hover(|s| s.bg(color("--interactive-background-hover")))
                    })
                    .when(!assigned || loading_slot, |this| this.opacity(0.45))
                    .tooltip(|_, cx| {
                        cx.new(|_| ActionTooltip("Preview locally (monitor only)")).into()
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if assigned && !loading_slot {
                            on_prev(
                                this,
                                SoundboardUiAction::PreviewCallEvent { slot: slot_kind },
                                window,
                                cx,
                            );
                        }
                    }))
                    .child("Preview"),
            )
            .child(
                div()
                    .id(SharedString::from(format!("psb-ce-clear-{}", slot_kind.key())))
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(6.))
                    .flex_shrink_0()
                    .bg(color("--background-mod-subtle"))
                    .border_1()
                    .border_color(rgba(0xFFFF_FF14))
                    .text_size(px(10.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if assigned {
                        color("--text-default")
                    } else {
                        color("--text-muted")
                    })
                    .when(assigned, |this| {
                        this.cursor_pointer()
                            .hover(|s| s.bg(rgba(0xED42_4538)))
                    })
                    .when(!assigned, |this| this.opacity(0.45))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if assigned {
                            on_clear(
                                this,
                                SoundboardUiAction::ClearCallEvent { slot: slot_kind },
                                window,
                                cx,
                            );
                        }
                    }))
                    .child("Clear"),
            )
            .into_any_element()
    };

    let call_sounds_strip = div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(4.))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .px(px(12.))
        .pb(px(8.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .w_full()
                .min_w_0()
                .px(px(8.))
                .py(px(6.))
                .rounded(px(8.))
                .bg(color("--background-base-low"))
                .border_1()
                .border_color(rgba(0xFFFF_FF14))
                .child(
                    div()
                        .text_size(px(9.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(color("--text-muted"))
                        .child("CALL SOUNDS"),
                )
                .child(render_slot_row(CallEventSlotKind::Join, cx))
                .child(render_slot_row(CallEventSlotKind::Leave, cx)),
        );

    div()
        .flex()
        .flex_col()
        .flex_1()
        .w_full()
        .min_w_0()
        .max_w_full()
        .min_h_0()
        .overflow_hidden()
        .child(search_row)
        .child(cat_row)
        .child(call_sounds_strip)
        .child(scroll_body)
        .into_any_element()
}
