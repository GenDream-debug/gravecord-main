//! Sticky 2-row studio footer shared across all 4 Soundboard popout tabs.
//! - Optional subtle amber hint when in a call with mic muted.
//! - Row 1 (Transport & Mode): Live Now Playing pill + progress bar, bold red `■ Stop`,
//!   `Single` / `Overlap` mode toggle, and `Hotkeys` / `Keys Off` toggle.
//! - Row 2 (Dual 50/50 Precision Mixer): `Call (TX)` and `You (Monitor)`
//!   interactive slider tracks with clickable mute toggle.

use super::slider::{SliderBoundsMap, StudioSliderProps, render_studio_slider};
use super::tile::ActionTooltip;
use crate::soundboard::contract::{
    PrivateSoundLibrary, SoundboardDragTarget, SoundboardMixMode, SoundboardPlaybackSnapshot,
    SoundboardUiAction,
};
use crate::ui::{color, icon};
use gpui::{
    AnyElement, Context, FontWeight, IntoElement, MouseButton, Window, div, prelude::*, px, rgba,
};

/// Converts a local click X coordinate into a clamped normalized slider ratio in `0.0..=1.0`.
#[cfg(test)]
pub(super) fn slider_ratio_from_x(click_x: f32, width: f32) -> f32 {
    if !click_x.is_finite() || !width.is_finite() || width <= 0.0 {
        return 0.0;
    }
    (click_x / width).clamp(0.0, 1.0)
}

/// Renders the sticky 2-row studio footer shared across all 4 Soundboard popout tabs.
pub(in crate::ui) fn render_mixer_bar<V: 'static>(
    lib: &PrivateSoundLibrary,
    snapshot: &SoundboardPlaybackSnapshot,
    in_call: bool,
    mic_muted: bool,
    bounds_map: SliderBoundsMap,
    on_action: impl Fn(&mut V, SoundboardUiAction, &mut Window, &mut Context<V>) + Clone + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let any_active = snapshot.any_active();
    let ticker_label = snapshot
        .now_playing_label()
        .unwrap_or_else(|| "Ready".to_owned());
    let ticker_progress = snapshot.primary_progress();

    let next_mix = match lib.mix_mode {
        SoundboardMixMode::Replace => SoundboardMixMode::Overlap,
        SoundboardMixMode::Overlap => SoundboardMixMode::Replace,
    };
    let is_mix = lib.mix_mode == SoundboardMixMode::Overlap;
    let hk_enabled = lib.global_hotkeys_enabled;

    let on_stop = on_action.clone();
    let on_mix = on_action.clone();
    let on_hk = on_action.clone();
    let on_tx = on_action.clone();
    let on_mon = on_action.clone();
    let on_mute = on_action;

    // Row 1: Transport & Mode.
    let row_transport = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        // Left: Live Now Playing pill with progress bar.
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .px(px(10.))
                .py(px(5.5))
                .rounded(px(8.))
                .bg(color("--background-base-low"))
                .border_1()
                .border_color(if any_active {
                    rgba(0x57F2_8755)
                } else {
                    rgba(0xFFFF_FF14)
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .child(div().w(px(7.)).h(px(7.)).rounded_full().flex_shrink_0().bg(
                            if any_active {
                                rgba(0x57F2_87FF)
                            } else {
                                color("--text-muted")
                            },
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(11.5))
                                .font_weight(if any_active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if any_active {
                                    color("--text-strong")
                                } else {
                                    color("--text-muted")
                                })
                                .child(ticker_label),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(3.))
                        .rounded(px(2.))
                        .bg(color("--background-mod-strong"))
                        .overflow_hidden()
                        .when(any_active, |this| {
                            this.child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(ticker_progress))
                                    .rounded(px(2.))
                                    .bg(rgba(0x5865_F2FF)),
                            )
                        }),
                ),
        )
        // Right: Stop, Single/Overlap, Hotkeys/Keys Off pills.
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.))
                .flex_none()
                .child(
                    div()
                        .id("psb-stop-all")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .h(px(28.))
                        .px(px(10.))
                        .rounded(px(8.))
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .border_1()
                        .border_color(if any_active {
                            rgba(0xED42_45FF)
                        } else {
                            rgba(0xED42_4544)
                        })
                        .bg(if any_active {
                            rgba(0xED42_45FF)
                        } else {
                            rgba(0xED42_452E)
                        })
                        .hover(move |style| {
                            style
                                .bg(if any_active {
                                    rgba(0xC936_39FF)
                                } else {
                                    rgba(0xED42_4555)
                                })
                                .border_color(rgba(0xED42_45AA))
                        })
                        .text_size(px(11.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(if any_active {
                            gpui::white()
                        } else {
                            rgba(0xFFFF_FFCC).into()
                        })
                        .tooltip(|_, cx| cx.new(|_| ActionTooltip("Stop all playing sounds")).into())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            on_stop(this, SoundboardUiAction::StopAll, window, cx);
                        }))
                        .child("■ Stop"),
                )
                .child(
                    div()
                        .w(px(1.))
                        .h(px(18.))
                        .flex_shrink_0()
                        .mx(px(2.))
                        .bg(rgba(0xFFFF_FF18)),
                )
                .child(
                    div()
                        .id("psb-mix-toggle")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.))
                        .h(px(28.))
                        .px(px(9.))
                        .rounded(px(8.))
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .bg(if is_mix {
                            rgba(0x3BA5_5D2E)
                        } else {
                            color("--background-mod-subtle")
                        })
                        .border_1()
                        .border_color(if is_mix {
                            rgba(0x3BA5_5D88)
                        } else {
                            rgba(0xFFFF_FF14)
                        })
                        .hover(move |style| {
                            if is_mix {
                                style.bg(rgba(0x3BA5_5D44))
                            } else {
                                style.bg(color("--interactive-background-hover"))
                            }
                        })
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if is_mix {
                            rgba(0x57F2_87FF)
                        } else {
                            color("--text-default")
                        })
                        .tooltip(|_, cx| {
                            cx.new(|_| ActionTooltip("Toggle Single / Overlap playback")).into()
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            on_mix(this, SoundboardUiAction::SetMixMode(next_mix), window, cx);
                        }))
                        .child(
                            div()
                                .w(px(6.))
                                .h(px(6.))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(if is_mix {
                                    rgba(0x57F2_87FF)
                                } else {
                                    color("--text-muted")
                                }),
                        )
                        .child(if is_mix { "Overlap" } else { "Single" }),
                )
                .child(
                    div()
                        .id("psb-hk-toggle")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.))
                        .h(px(28.))
                        .px(px(9.))
                        .rounded(px(8.))
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .bg(if hk_enabled {
                            rgba(0x5865_F228)
                        } else {
                            color("--background-mod-subtle")
                        })
                        .border_1()
                        .border_color(if hk_enabled {
                            rgba(0x5865_F277)
                        } else {
                            rgba(0xFFFF_FF14)
                        })
                        .hover(move |style| {
                            if hk_enabled {
                                style.bg(rgba(0x5865_F23D))
                            } else {
                                style.bg(color("--interactive-background-hover"))
                            }
                        })
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if hk_enabled {
                            color("--text-strong")
                        } else {
                            color("--text-muted")
                        })
                        .tooltip(|_, cx| {
                            cx.new(|_| ActionTooltip("Toggle global soundboard hotkeys")).into()
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            on_hk(
                                this,
                                SoundboardUiAction::SetGlobalHotkeysEnabled(!hk_enabled),
                                window,
                                cx,
                            );
                        }))
                        .child(
                            div()
                                .w(px(6.))
                                .h(px(6.))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(if hk_enabled {
                                    rgba(0x5865_F2FF)
                                } else {
                                    color("--text-muted")
                                }),
                        )
                        .child(if hk_enabled { "Hotkeys" } else { "Keys Off" }),
                ),
        );

    // Row 2: Dual full-width evenly-split volume mixer.
    let tx_pct = (if lib.tx_volume.is_finite() {
        lib.tx_volume.clamp(0.0, 1.0)
    } else {
        1.0
    } * 100.0)
        .round() as u32;
    let mon_pct = (if lib.monitor_volume.is_finite() {
        lib.monitor_volume.clamp(0.0, 1.0)
    } else {
        1.0
    } * 100.0)
        .round() as u32;
    let on_tx_drag = on_tx.clone();
    let on_mon_drag = on_mon.clone();
    let tx_bounds = bounds_map.clone();
    let mon_bounds = bounds_map;

    let row_mixer = div()
        .flex()
        .flex_row()
        .items_end()
        .gap(px(12.))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        // Left column: Call (TX).
        .child(
            div()
                .flex()
                .flex_row()
                .items_end()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(render_studio_slider(
                    StudioSliderProps {
                        id: "psb-tx-vol",
                        target: SoundboardDragTarget::TxVolume,
                        label: "Call (TX)",
                        readout: format!("{tx_pct}%"),
                        ratio: lib.tx_volume,
                        muted: false,
                        accent_rgb: 0x5865F2,
                        bounds_map: tx_bounds,
                    },
                    move |this, ratio, window, cx| {
                        on_tx(this, SoundboardUiAction::SetTxVolume(ratio), window, cx);
                    },
                    move |this, target, ratio, window, cx| {
                        on_tx_drag(
                            this,
                            SoundboardUiAction::BeginDrag { target, ratio },
                            window,
                            cx,
                        );
                    },
                    cx,
                )),
        )
        // Subtle divider separating Call (TX) from You (Monitor) + mute toggle.
        .child(
            div()
                .w(px(1.))
                .h(px(34.))
                .flex_shrink_0()
                .bg(rgba(0xFFFF_FF14)),
        )
        // Right column: grouped Mute toggle + You (Monitor).
        .child(
            div()
                .flex()
                .flex_row()
                .items_end()
                .gap(px(6.))
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .pl(px(6.))
                .pr(px(4.))
                .py(px(2.))
                .rounded(px(8.))
                .bg(if lib.monitor_muted {
                    rgba(0xED42_4518)
                } else {
                    rgba(0xFFFF_FF06)
                })
                .border_1()
                .border_color(if lib.monitor_muted {
                    rgba(0xED42_4544)
                } else {
                    rgba(0xFFFF_FF0C)
                })
                .child({
                    let tip_label = if lib.monitor_muted {
                        "Unmute monitor"
                    } else {
                        "Mute monitor"
                    };
                    div()
                        .id("psb-mon-mute")
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(28.))
                        .h(px(28.))
                        .rounded(px(7.))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .border_1()
                        .border_color(if lib.monitor_muted {
                            rgba(0xED42_4588)
                        } else {
                            rgba(0xFFFF_FF14)
                        })
                        .bg(if lib.monitor_muted {
                            rgba(0xED42_4538)
                        } else {
                            color("--background-mod-subtle")
                        })
                        .hover(|style| style.bg(color("--interactive-background-hover")))
                        .text_size(px(12.))
                        .text_color(if lib.monitor_muted {
                            rgba(0xED42_45FF)
                        } else {
                            color("--text-default")
                        })
                        .tooltip(move |_, cx| cx.new(|_| ActionTooltip(tip_label)).into())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            on_mute(this, SoundboardUiAction::ToggleMonitorMute, window, cx);
                        }))
                        .child(if lib.monitor_muted {
                            div().child("🔇").into_any_element()
                        } else {
                            icon("sb_speaker", 13., "--text-default").into_any_element()
                        })
                })
                .child(render_studio_slider(
                    StudioSliderProps {
                        id: "psb-mon-vol",
                        target: SoundboardDragTarget::MonitorVolume,
                        label: "You (Monitor)",
                        readout: if lib.monitor_muted {
                            "MUTE".to_owned()
                        } else {
                            format!("{mon_pct}%")
                        },
                        ratio: lib.monitor_volume,
                        muted: lib.monitor_muted,
                        accent_rgb: 0x3BA55D,
                        bounds_map: mon_bounds,
                    },
                    move |this, ratio, window, cx| {
                        on_mon(
                            this,
                            SoundboardUiAction::SetMonitorVolume(ratio),
                            window,
                            cx,
                        );
                    },
                    move |this, target, ratio, window, cx| {
                        on_mon_drag(
                            this,
                            SoundboardUiAction::BeginDrag { target, ratio },
                            window,
                            cx,
                        );
                    },
                    cx,
                )),
        );

    let show_muted_hint = in_call && mic_muted;

    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(8.))
        .w_full()
        .min_w_0()
        .max_w_full()
        .overflow_hidden()
        .px(px(12.))
        .py(px(10.))
        .bg(color("--background-base-lowest"))
        .border_t_1()
        .border_color(rgba(0xFFFF_FF14))
        .when(show_muted_hint, |this| {
            this.child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgba(0xFEE7_5CFF))
                    .child("Mic muted — sounds play locally only"),
            )
        })
        .child(row_transport)
        .child(row_mixer)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::slider_ratio_from_x;

    #[test]
    fn slider_ratio_clamps_within_unit_interval() {
        assert_eq!(slider_ratio_from_x(-12.0, 100.0), 0.0);
        assert_eq!(slider_ratio_from_x(0.0, 100.0), 0.0);
        assert!((slider_ratio_from_x(25.0, 100.0) - 0.25).abs() < 1e-6);
        assert!((slider_ratio_from_x(50.0, 100.0) - 0.5).abs() < 1e-6);
        assert_eq!(slider_ratio_from_x(100.0, 100.0), 1.0);
        assert_eq!(slider_ratio_from_x(180.0, 100.0), 1.0);
    }

    #[test]
    fn slider_ratio_handles_invalid_inputs() {
        assert_eq!(slider_ratio_from_x(40.0, 0.0), 0.0);
        assert_eq!(slider_ratio_from_x(40.0, -50.0), 0.0);
        assert_eq!(slider_ratio_from_x(f32::NAN, 100.0), 0.0);
        assert_eq!(slider_ratio_from_x(50.0, f32::INFINITY), 0.0);
    }
}
