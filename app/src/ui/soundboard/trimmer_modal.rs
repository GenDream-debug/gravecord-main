//! Creative Studio Sound Editor & Waveform Trimmer modal.
//! Provides an interactive 64-bar waveform canvas with shaded cut regions,
//! draggable/clickable start & end trim handles backed by real painted bounds,
//! precision stepper controls, live playhead, fade-in/fade-out, gain &
//! auto-normalize, loop toggle, quick emoji & accent color pickers, custom
//! category editor, global hotkey recorder with conflict badge, and instant
//! preview/test/stop buttons.

use super::slider::{SliderBoundsMap, StudioSliderProps, ratio_from_bounds, render_studio_slider};
use super::tile::accent_rgba;
use crate::editor::Editor;
use crate::soundboard::contract::{
    ACCENT_PALETTE, HotkeyCombo, PrivateSoundEditDraft, PrivateSoundEntry, PrivateSoundId,
    QUICK_EMOJIS, SoundboardDragTarget, SoundboardPlaybackSnapshot, SoundboardUiAction,
    WAVEFORM_BINS, clean_f32,
};
use crate::soundboard::hotkeys::{HotkeyConflict, format_hotkey};
use crate::ui::{color, icon};
use gpui::{
    AnyElement, Context, Entity, FontWeight, IntoElement, MouseButton, SharedString, Window,
    canvas, div, prelude::*, px, rgba,
};

/// Which trim boundary handle is being dragged/edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrimHandle {
    Start,
    End,
}

/// Minimum playable trim window in milliseconds.
const MIN_TRIM_GAP_MS: u32 = 50;
/// Precision step size in milliseconds for Start/End stepper buttons.
const TRIM_STEP_MS: u32 = 100;
/// Default waveform canvas width used before layout updates.
const DEFAULT_WAVEFORM_WIDTH: f32 = 540.;
/// Height of the interactive waveform canvas in pixels.
const WAVEFORM_HEIGHT: f32 = 112.;

/// Local draft mutations emitted by the trimmer modal so edits update smoothly
/// before the user commits with **Save**.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) enum TrimmerLocalEvent {
    SetEmoji(Option<String>),
    SetAccent(u32),
    SetCategory(String),
    SetTrimStart(u32),
    SetTrimEnd(Option<u32>),
    SetFadeIn(u16),
    SetFadeOut(u16),
    SetGain(f32),
    ToggleAutoNormalize,
    ToggleLoop,
    ToggleRecordHotkey,
    ClearHotkey,
    StartDrag(TrimHandle),
    StopDrag,
}

/// Editable modal state for one private sound clip.
pub struct TrimmerState {
    pub id: PrivateSoundId,
    pub name_editor: Entity<Editor>,
    pub category_editor: Entity<Editor>,
    pub emoji: Option<String>,
    pub accent_color: u32,
    pub category: String,
    pub new_category_editor: Option<Entity<Editor>>,
    pub duration_ms: u32,
    pub trim_start_ms: u32,
    pub trim_end_ms: Option<u32>,
    pub fade_in_ms: u16,
    pub fade_out_ms: u16,
    pub gain: f32,
    pub auto_normalize: bool,
    pub loop_enabled: bool,
    pub hotkey: Option<HotkeyCombo>,
    pub recording_hotkey: bool,
    pub dragging_handle: Option<TrimHandle>,
    pub waveform_peaks: Vec<u8>,
    pub waveform_width: f32,
}

impl TrimmerState {
    /// Creates an editor draft initialized from a persisted [`PrivateSoundEntry`].
    pub fn from_entry(
        entry: &PrivateSoundEntry,
        name_editor: Entity<Editor>,
        category_editor: Entity<Editor>,
    ) -> Self {
        Self {
            id: entry.id.clone(),
            name_editor,
            category_editor,
            emoji: entry.emoji.clone(),
            accent_color: entry.accent_color & 0x00FF_FFFF,
            category: entry.category.clone(),
            new_category_editor: None,
            duration_ms: entry.duration_ms,
            trim_start_ms: entry.trim_start_ms,
            trim_end_ms: entry.trim_end_ms,
            fade_in_ms: entry.fade_in_ms,
            fade_out_ms: entry.fade_out_ms,
            gain: clean_f32(entry.gain, 0.0, 2.0, 1.0),
            auto_normalize: entry.auto_normalize,
            loop_enabled: entry.loop_enabled,
            hotkey: entry.hotkey.clone(),
            recording_hotkey: false,
            dragging_handle: None,
            waveform_peaks: entry.waveform_peaks.clone(),
            waveform_width: DEFAULT_WAVEFORM_WIDTH,
        }
    }

    /// Produces the [`PrivateSoundEditDraft`] emitted on **Save**.
    pub fn to_draft(&self, name: String) -> PrivateSoundEditDraft {
        let trimmed_name = name.trim();
        let final_name = if trimmed_name.is_empty() {
            "Untitled Sound".to_owned()
        } else {
            trimmed_name.to_owned()
        };
        let end_ms = self.trim_end_ms.filter(|&e| e < self.duration_ms);
        PrivateSoundEditDraft {
            id: self.id.clone(),
            name: final_name,
            emoji: self.emoji.clone(),
            accent_color: self.accent_color & 0x00FF_FFFF,
            category: self.category.clone(),
            trim_start_ms: self.trim_start_ms.min(self.duration_ms),
            trim_end_ms: end_ms,
            fade_in_ms: self.fade_in_ms.min(500),
            fade_out_ms: self.fade_out_ms.min(500),
            gain: clean_f32(self.gain, 0.0, 2.0, 1.0),
            auto_normalize: self.auto_normalize,
            loop_enabled: self.loop_enabled,
            hotkey: self.hotkey.clone(),
        }
    }
}

/// Formats milliseconds as `M:SS.d` rounded to the nearest tenth of a second.
fn format_duration_tenths(ms: u32) -> String {
    let total_tenths = (ms.saturating_add(50)) / 100;
    let tenths = total_tenths % 10;
    let total_secs = total_tenths / 10;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins}:{secs:02}.{tenths}")
}

/// Converts a millisecond timestamp to a normalized ratio in `0.0..=1.0`.
pub fn ms_to_ratio(ms: u32, duration_ms: u32) -> f32 {
    if duration_ms == 0 {
        return 0.0;
    }
    (ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
}

/// Converts a pixel X offset inside a waveform of `width` px to a clamped millisecond timestamp.
pub fn px_to_ms(x: f32, width: f32, duration_ms: u32) -> u32 {
    if duration_ms == 0 || !x.is_finite() || !width.is_finite() || width <= 0.0 {
        return 0;
    }
    let ratio = (x / width).clamp(0.0, 1.0);
    (ratio * duration_ms as f32).round() as u32
}

/// Clamps `(start_ms, end_ms)` when dragging either trim handle so bounds remain valid
/// and non-overlapping within `0..=duration_ms`.
pub fn clamp_trim_range(
    handle: TrimHandle,
    target_ms: u32,
    start_ms: u32,
    end_ms: u32,
    duration_ms: u32,
) -> (u32, u32) {
    if duration_ms == 0 {
        return (0, 0);
    }
    let min_gap = MIN_TRIM_GAP_MS.min(duration_ms);
    let cur_start = start_ms.min(duration_ms);
    let cur_end = end_ms.clamp(cur_start, duration_ms);

    match handle {
        TrimHandle::Start => {
            let max_start = cur_end.saturating_sub(min_gap);
            let next_start = target_ms.min(max_start);
            (next_start, cur_end)
        }
        TrimHandle::End => {
            let min_end = cur_start.saturating_add(min_gap).min(duration_ms);
            let next_end = target_ms.clamp(min_end, duration_ms);
            (cur_start, next_end)
        }
    }
}

/// Normalizes waveform peaks into exactly `WAVEFORM_BINS` bars (`0.08..=1.0`).
fn full_waveform_bars(peaks: &[u8]) -> Vec<f32> {
    if peaks.is_empty() {
        return (0..WAVEFORM_BINS)
            .map(|i| {
                let t = i as f32 / WAVEFORM_BINS as f32;
                0.18 + 0.35 * (t * std::f32::consts::PI * 5.0).sin().abs()
            })
            .collect();
    }
    let src_len = peaks.len();
    (0..WAVEFORM_BINS)
        .map(|i| {
            let start = (i * src_len) / WAVEFORM_BINS;
            let end = (((i + 1) * src_len) / WAVEFORM_BINS)
                .max(start + 1)
                .min(src_len);
            let peak = peaks[start..end].iter().copied().max().unwrap_or(0);
            (f32::from(peak) / 255.0).clamp(0.08, 1.0)
        })
        .collect()
}

/// Renders a compact `-0.1s` / `+0.1s` precision step button.
fn render_step_btn<V: 'static>(
    id: &'static str,
    label: &'static str,
    on_press: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    div()
        .id(SharedString::from(id))
        .h(px(22.))
        .px(px(7.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .cursor_pointer()
        .bg(color("--background-mod-subtle"))
        .hover(|style| style.bg(color("--interactive-background-hover")))
        .border_1()
        .border_color(color("--border-subtle"))
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color("--text-default"))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            on_press(this, window, cx);
        }))
        .child(label)
        .into_any_element()
}

/// Renders a draggable trim boundary handle (`16 px` hitbox centered on a `3 px` white bar
/// with a top `S` / `E` grip pill).
#[allow(clippy::too_many_arguments)]
fn render_trim_handle<V: 'static>(
    id: &'static str,
    pill_label: &'static str,
    target: SoundboardDragTarget,
    ratio: f32,
    fallback_ratio: f32,
    accent: u32,
    bounds_map: SliderBoundsMap,
    on_drag_start: impl Fn(&mut V, SoundboardUiAction, &mut Window, &mut Context<V>) + Clone + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let clamped = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        fallback_ratio
    };
    let is_start = matches!(target, SoundboardDragTarget::TrimmerStart);

    div()
        .id(SharedString::from(id))
        .absolute()
        .top_0()
        .bottom_0()
        .left(gpui::relative(clamped))
        .ml(px(-8.))
        .w(px(16.))
        .flex()
        .flex_col()
        .items_center()
        .cursor_col_resize()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let next_ratio = bounds_map
                    .borrow()
                    .get(&target)
                    .copied()
                    .map(|bounds| ratio_from_bounds(event.position.x, bounds))
                    .unwrap_or(clamped);
                on_drag_start(
                    this,
                    SoundboardUiAction::BeginDrag {
                        target,
                        ratio: next_ratio,
                    },
                    window,
                    cx,
                );
            }),
        )
        // Top grip pill (`S` / `E`).
        .child(
            div()
                .mt(px(-6.))
                .w(px(16.))
                .h(px(16.))
                .rounded(px(5.))
                .flex()
                .items_center()
                .justify_center()
                .bg(if is_start {
                    accent_rgba(accent, 0xFF).into()
                } else {
                    gpui::white()
                })
                .border_1()
                .border_color(if is_start {
                    gpui::white()
                } else {
                    accent_rgba(accent, 0xFF).into()
                })
                .text_size(px(9.5))
                .font_weight(FontWeight::BOLD)
                .text_color(if is_start {
                    gpui::white()
                } else {
                    accent_rgba(accent, 0xFF).into()
                })
                .child(pill_label),
        )
        // Crisp 3 px vertical indicator bar centered inside the 16 px hitbox.
        .child(div().flex_1().w(px(3.)).bg(gpui::white()))
        .into_any_element()
}

/// Renders the Sound Editor & Waveform Trimmer studio modal.
#[allow(clippy::too_many_arguments)]
pub(in crate::ui) fn render_trimmer_modal<V: 'static>(
    state: &TrimmerState,
    categories: &[String],
    snapshot: &SoundboardPlaybackSnapshot,
    hotkey_conflict: Option<&HotkeyConflict>,
    in_call: bool,
    bounds_map: SliderBoundsMap,
    on_action: impl Fn(&mut V, SoundboardUiAction, &mut Window, &mut Context<V>) + Clone + 'static,
    on_local: impl Fn(&mut V, TrimmerLocalEvent, &mut Window, &mut Context<V>) + Clone + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let accent = state.accent_color & 0x00FF_FFFF;
    let total_ms = state.duration_ms;
    let start_ms = state.trim_start_ms.min(total_ms);
    let end_ms = state
        .trim_end_ms
        .unwrap_or(total_ms)
        .clamp(start_ms, total_ms);
    let selected_ms = end_ms.saturating_sub(start_ms);

    let start_ratio = ms_to_ratio(start_ms, total_ms);
    let end_ratio = if total_ms == 0 {
        1.0
    } else {
        ms_to_ratio(end_ms, total_ms)
    };
    let bars = full_waveform_bars(&state.waveform_peaks);
    let playhead_ratio = snapshot
        .progress_of(&state.id)
        .map(|p| start_ratio + p * (end_ratio - start_ratio));
    let is_playing = snapshot.is_playing(&state.id);

    let on_close_bg = on_action.clone();
    let on_close_x = on_action.clone();
    let on_preview = on_action.clone();
    let on_test_call = on_action.clone();
    let on_stop_preview = on_action.clone();
    let on_drag_start_wf = on_action.clone();
    let on_drag_start_start = on_action.clone();
    let on_drag_start_end = on_action.clone();
    let on_drag_start_gain = on_action.clone();
    let on_drag_start_fade_in = on_action.clone();
    let on_drag_start_fade_out = on_action.clone();
    let on_share = on_action.clone();
    let on_delete = on_action.clone();
    let on_cancel = on_action.clone();
    let on_save = on_action;

    // Draft snapshot for save/preview actions.
    let preview_id = state.id.clone();
    let call_id = state.id.clone();
    let preview_trim_end = (end_ms < total_ms).then_some(end_ms);
    let preview_fade_in = state.fade_in_ms;
    let preview_fade_out = state.fade_out_ms;
    let preview_gain = state.gain;
    let preview_norm = state.auto_normalize;

    let save_id = state.id.clone();
    let save_name_editor = state.name_editor.clone();
    let save_cat_editor = state.category_editor.clone();
    let save_emoji = state.emoji.clone();
    let save_accent = accent;
    let save_fallback_category = state.category.clone();
    let save_start = start_ms;
    let save_end = preview_trim_end;
    let save_fade_in = state.fade_in_ms;
    let save_fade_out = state.fade_out_ms;
    let save_gain = state.gain;
    let save_norm = state.auto_normalize;
    let save_loop = state.loop_enabled;
    let save_hotkey = state.hotkey.clone();

    let share_id = state.id.clone();
    let delete_id = state.id.clone();

    // Clone bounds maps for canvas + waveform + handles + studio sliders.
    let wf_canvas_bounds = bounds_map.clone();
    let wf_click_bounds = bounds_map.clone();
    let start_handle_bounds = bounds_map.clone();
    let end_handle_bounds = bounds_map.clone();
    let gain_bounds = bounds_map.clone();
    let fade_in_bounds = bounds_map.clone();
    let fade_out_bounds = bounds_map;

    // Interactive 64-bar waveform canvas with real painted bounds and generous trim handles.
    let waveform = div()
        .id("psb-trim-waveform")
        .relative()
        .w_full()
        .h(px(WAVEFORM_HEIGHT))
        .mt(px(6.))
        .cursor_col_resize()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener({
                let on_local_jump = on_local.clone();
                move |this, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let ratio = wf_click_bounds
                        .borrow()
                        .get(&SoundboardDragTarget::TrimmerStart)
                        .copied()
                        .map(|bounds| ratio_from_bounds(event.position.x, bounds))
                        .unwrap_or(start_ratio);
                    let dist_start = (ratio - start_ratio).abs();
                    let dist_end = (ratio - end_ratio).abs();
                    let target_ms = (ratio * total_ms as f32).round() as u32;
                    let target = if dist_start <= dist_end {
                        let (next_s, _) = clamp_trim_range(
                            TrimHandle::Start,
                            target_ms,
                            start_ms,
                            end_ms,
                            total_ms,
                        );
                        on_local_jump(this, TrimmerLocalEvent::SetTrimStart(next_s), window, cx);
                        SoundboardDragTarget::TrimmerStart
                    } else {
                        let (_, next_e) = clamp_trim_range(
                            TrimHandle::End,
                            target_ms,
                            start_ms,
                            end_ms,
                            total_ms,
                        );
                        let opt = (next_e < total_ms).then_some(next_e);
                        on_local_jump(this, TrimmerLocalEvent::SetTrimEnd(opt), window, cx);
                        SoundboardDragTarget::TrimmerEnd
                    };
                    on_drag_start_wf(
                        this,
                        SoundboardUiAction::BeginDrag { target, ratio },
                        window,
                        cx,
                    );
                }
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener({
                let on_local_up = on_local.clone();
                move |this, _, window, cx| {
                    on_local_up(this, TrimmerLocalEvent::StopDrag, window, cx);
                }
            }),
        )
        // Clipped rounded waveform body (bars + shaded cut regions + playhead).
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(10.))
                .overflow_hidden()
                .bg(color("--background-base-lowest"))
                .border_1()
                .border_color(color("--border-subtle"))
                // 64 waveform bars.
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .px(px(4.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(2.))
                        .children(bars.into_iter().enumerate().map(|(idx, level)| {
                            let bar_ratio = (idx as f32 + 0.5) / WAVEFORM_BINS as f32;
                            let inside = bar_ratio >= start_ratio && bar_ratio <= end_ratio;
                            let bar_h = (level * (WAVEFORM_HEIGHT - 20.)).max(4.);
                            div().flex_1().h_full().flex().items_center().child(
                                div().w_full().h(px(bar_h)).rounded(px(2.)).bg(if inside {
                                    accent_rgba(accent, 0xEE)
                                } else {
                                    rgba(0xFFFF_FF28)
                                }),
                            )
                        })),
                )
                // Left shaded cut region.
                .when(start_ratio > 0.0, |this| {
                    this.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .w(gpui::relative(start_ratio))
                            .bg(rgba(0x0000_0088)),
                    )
                })
                // Right shaded cut region.
                .when(end_ratio < 1.0, |this| {
                    this.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(gpui::relative((1.0 - end_ratio).clamp(0.0, 1.0)))
                            .bg(rgba(0x0000_0088)),
                    )
                })
                // Live yellow playhead synced to snapshot.
                .when_some(playhead_ratio, |this, ratio| {
                    this.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(gpui::relative(ratio.clamp(0.0, 1.0)))
                            .w(px(2.))
                            .bg(rgba(0xFEE7_5CFF)),
                    )
                }),
        )
        // Zero-cost canvas overlay recording exact painted waveform bounds.
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, _, _| {
                    let mut map = wf_canvas_bounds.borrow_mut();
                    map.insert(SoundboardDragTarget::TrimmerStart, bounds);
                    map.insert(SoundboardDragTarget::TrimmerEnd, bounds);
                },
            )
            .absolute()
            .inset_0(),
        )
        // Generous Start drag handle (`16 px` hitbox centered on crisp `3 px` bar + `S` pill).
        .child(render_trim_handle(
            "psb-trim-handle-start",
            "S",
            SoundboardDragTarget::TrimmerStart,
            start_ratio,
            0.0,
            accent,
            start_handle_bounds,
            on_drag_start_start,
            cx,
        ))
        // Generous End drag handle (`16 px` hitbox centered on crisp `3 px` bar + `E` pill).
        .child(render_trim_handle(
            "psb-trim-handle-end",
            "E",
            SoundboardDragTarget::TrimmerEnd,
            end_ratio,
            1.0,
            accent,
            end_handle_bounds,
            on_drag_start_end,
            cx,
        ));

    // Precision Start / End steppers + Reset Trim + Selected duration readout.
    let on_start_dec = on_local.clone();
    let on_start_inc = on_local.clone();
    let on_end_dec = on_local.clone();
    let on_end_inc = on_local.clone();
    let on_reset_trim = on_local.clone();

    let stepper_row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .text_size(px(11.))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                // Start stepper group.
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_color(color("--text-muted"))
                                .child(format!("Start: {}", format_duration_tenths(start_ms))),
                        )
                        .child(render_step_btn(
                            "psb-trim-start-dec",
                            "-0.1s",
                            move |this, window, cx| {
                                let (next_s, _) = clamp_trim_range(
                                    TrimHandle::Start,
                                    start_ms.saturating_sub(TRIM_STEP_MS),
                                    start_ms,
                                    end_ms,
                                    total_ms,
                                );
                                on_start_dec(
                                    this,
                                    TrimmerLocalEvent::SetTrimStart(next_s),
                                    window,
                                    cx,
                                );
                            },
                            cx,
                        ))
                        .child(render_step_btn(
                            "psb-trim-start-inc",
                            "+0.1s",
                            move |this, window, cx| {
                                let (next_s, _) = clamp_trim_range(
                                    TrimHandle::Start,
                                    start_ms.saturating_add(TRIM_STEP_MS),
                                    start_ms,
                                    end_ms,
                                    total_ms,
                                );
                                on_start_inc(
                                    this,
                                    TrimmerLocalEvent::SetTrimStart(next_s),
                                    window,
                                    cx,
                                );
                            },
                            cx,
                        )),
                )
                // End stepper group.
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_color(color("--text-muted"))
                                .child(format!("End: {}", format_duration_tenths(end_ms))),
                        )
                        .child(render_step_btn(
                            "psb-trim-end-dec",
                            "-0.1s",
                            move |this, window, cx| {
                                let (_, next_e) = clamp_trim_range(
                                    TrimHandle::End,
                                    end_ms.saturating_sub(TRIM_STEP_MS),
                                    start_ms,
                                    end_ms,
                                    total_ms,
                                );
                                let opt = (next_e < total_ms).then_some(next_e);
                                on_end_dec(this, TrimmerLocalEvent::SetTrimEnd(opt), window, cx);
                            },
                            cx,
                        ))
                        .child(render_step_btn(
                            "psb-trim-end-inc",
                            "+0.1s",
                            move |this, window, cx| {
                                let (_, next_e) = clamp_trim_range(
                                    TrimHandle::End,
                                    end_ms.saturating_add(TRIM_STEP_MS),
                                    start_ms,
                                    end_ms,
                                    total_ms,
                                );
                                let opt = (next_e < total_ms).then_some(next_e);
                                on_end_inc(this, TrimmerLocalEvent::SetTrimEnd(opt), window, cx);
                            },
                            cx,
                        )),
                )
                // Reset Trim button.
                .child(render_step_btn(
                    "psb-trim-reset",
                    "Reset Trim",
                    move |this, window, cx| {
                        on_reset_trim(this, TrimmerLocalEvent::SetTrimStart(0), window, cx);
                        on_reset_trim(this, TrimmerLocalEvent::SetTrimEnd(None), window, cx);
                    },
                    cx,
                )),
        )
        // Live selected duration readout.
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color("--text-default"))
                .child(format!("Selected: {}", format_duration_tenths(selected_ms))),
        );

    // Preview, Test in Call & conditional bright red Stop row.
    let preview_row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .id("psb-trim-preview")
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.))
                .h(px(30.))
                .px(px(12.))
                .rounded(px(6.))
                .cursor_pointer()
                .bg(color("--background-mod-subtle"))
                .hover(|style| style.bg(color("--interactive-background-hover")))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color("--text-strong"))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    on_preview(
                        this,
                        SoundboardUiAction::PreviewSelection {
                            id: preview_id.clone(),
                            trim_start_ms: start_ms,
                            trim_end_ms: preview_trim_end,
                            fade_in_ms: preview_fade_in,
                            fade_out_ms: preview_fade_out,
                            gain: preview_gain,
                            auto_normalize: preview_norm,
                        },
                        window,
                        cx,
                    );
                }))
                .child("Preview Selection (Local)"),
        )
        .child(
            div()
                .id("psb-trim-test-call")
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.))
                .h(px(30.))
                .px(px(12.))
                .rounded(px(6.))
                .cursor_pointer()
                .bg(if in_call {
                    accent_rgba(accent, 0xFF)
                } else {
                    color("--background-mod-subtle")
                })
                .hover(move |style| {
                    style.bg(if in_call {
                        accent_rgba(accent, 0xDD)
                    } else {
                        color("--interactive-background-hover")
                    })
                })
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if in_call {
                    gpui::white()
                } else {
                    color("--text-muted").into()
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    on_test_call(
                        this,
                        SoundboardUiAction::TestInCallSelection {
                            id: call_id.clone(),
                            trim_start_ms: start_ms,
                            trim_end_ms: preview_trim_end,
                            fade_in_ms: preview_fade_in,
                            fade_out_ms: preview_fade_out,
                            gain: preview_gain,
                            auto_normalize: preview_norm,
                        },
                        window,
                        cx,
                    );
                }))
                .child(icon(
                    "sb_play",
                    12.,
                    if in_call { "--white" } else { "--text-muted" },
                ))
                .child("Test in Call"),
        )
        .when(is_playing, |this| {
            this.child(
                div()
                    .id("psb-trim-stop")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(5.))
                    .h(px(30.))
                    .px(px(12.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .bg(rgba(0xED42_45FF))
                    .hover(|style| style.bg(rgba(0xC936_39FF)))
                    .text_size(px(12.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(gpui::white())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        on_stop_preview(this, SoundboardUiAction::StopPreview, window, cx);
                    }))
                    .child("■ Stop"),
            )
        });

    // Quick Emoji strip + Clear chip.
    let on_clear_emoji = on_local.clone();
    let emoji_strip = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(4.))
        .children(QUICK_EMOJIS.iter().map(|&emoji| {
            let selected = state.emoji.as_deref() == Some(emoji);
            let on_local_emoji = on_local.clone();
            div()
                .id(SharedString::from(format!("psb-emoji-{emoji}")))
                .flex()
                .items_center()
                .justify_center()
                .w(px(28.))
                .h(px(28.))
                .rounded(px(6.))
                .cursor_pointer()
                .bg(if selected {
                    accent_rgba(accent, 0x55)
                } else {
                    color("--background-base-low")
                })
                .border_1()
                .border_color(if selected {
                    accent_rgba(accent, 0xEE)
                } else {
                    rgba(0x0000_0000)
                })
                .hover(|style| style.bg(color("--interactive-background-hover")))
                .text_size(px(15.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    on_local_emoji(
                        this,
                        TrimmerLocalEvent::SetEmoji(Some(emoji.to_owned())),
                        window,
                        cx,
                    );
                }))
                .child(emoji)
        }))
        .child(
            div()
                .id("psb-emoji-clear")
                .h(px(28.))
                .px(px(8.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .bg(color("--background-mod-subtle"))
                .hover(|style| style.bg(color("--interactive-background-hover")))
                .border_1()
                .border_color(color("--border-subtle"))
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color("--text-muted"))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    on_clear_emoji(this, TrimmerLocalEvent::SetEmoji(None), window, cx);
                }))
                .child("Clear"),
        );

    // 10 Color Accent Swatches.
    let swatches =
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.))
            .children(ACCENT_PALETTE.iter().map(|&swatch| {
                let selected = (swatch & 0x00FF_FFFF) == accent;
                let on_local_color = on_local.clone();
                div()
                    .id(SharedString::from(format!("psb-swatch-{swatch:06x}")))
                    .w(px(24.))
                    .h(px(24.))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(accent_rgba(swatch, 0xFF))
                    .border_2()
                    .border_color(if selected {
                        gpui::white()
                    } else {
                        rgba(0x0000_0033).into()
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        on_local_color(this, TrimmerLocalEvent::SetAccent(swatch), window, cx);
                    }))
            }));

    // Category picker pills (syncing custom category_editor text when clicked).
    let cat_editor_for_pills = state.category_editor.clone();
    let category_picker = div().flex().flex_row().flex_wrap().gap(px(5.)).children(
        categories
            .iter()
            .filter(|c| !c.eq_ignore_ascii_case("All"))
            .map(|cat| {
                let cat_owned = cat.clone();
                let cat_for_ed = cat.clone();
                let ed_clone = cat_editor_for_pills.clone();
                let selected = state.category.eq_ignore_ascii_case(cat);
                let on_local_cat = on_local.clone();
                div()
                    .id(SharedString::from(format!("psb-trim-cat-{cat}")))
                    .px(px(9.))
                    .py(px(3.))
                    .rounded(px(12.))
                    .cursor_pointer()
                    .bg(if selected {
                        accent_rgba(accent, 0xFF)
                    } else {
                        color("--background-mod-subtle")
                    })
                    .hover(move |style| {
                        style.bg(if selected {
                            accent_rgba(accent, 0xDD)
                        } else {
                            color("--interactive-background-hover")
                        })
                    })
                    .text_size(px(11.))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if selected {
                        gpui::white()
                    } else {
                        color("--text-default").into()
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        ed_clone.update(cx, |ed, cx| {
                            ed.set_text(&cat_for_ed);
                            cx.notify();
                        });
                        on_local_cat(
                            this,
                            TrimmerLocalEvent::SetCategory(cat_owned.clone()),
                            window,
                            cx,
                        );
                    }))
                    .child(cat.clone())
            }),
    );

    // Hotkey recorder row with conflict warning badge.
    let hotkey_text = if state.recording_hotkey {
        "Press any key combo…".to_owned()
    } else if let Some(combo) = state.hotkey.as_ref() {
        format_hotkey(combo)
    } else {
        "Click to Record".to_owned()
    };
    let on_rec = on_local.clone();
    let on_clr = on_local.clone();
    let on_norm = on_local.clone();
    let on_loop = on_local.clone();
    let on_gain = on_local.clone();
    let on_fade_in = on_local.clone();
    let on_fade_out = on_local;

    div()
        .id("psb-trimmer-backdrop")
        .occlude()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .p(px(16.))
        .bg(rgba(0x0000_00AA))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                on_close_bg(this, SoundboardUiAction::CloseEditor, window, cx);
            }),
        )
        .child(
            div()
                .id("psb-trimmer-modal")
                .occlude()
                .flex()
                .flex_col()
                .w(px(640.))
                .max_w_full()
                .max_h(px(680.))
                .rounded(px(14.))
                .overflow_hidden()
                .bg(color("--background-surface-high"))
                .border_1()
                .border_color(color("--border-subtle"))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                // Fixed Header.
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(18.))
                        .py(px(14.))
                        .border_b_1()
                        .border_color(color("--border-subtle"))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .w(px(10.))
                                        .h(px(10.))
                                        .rounded_full()
                                        .bg(accent_rgba(accent, 0xFF)),
                                )
                                .child(
                                    div()
                                        .text_size(px(16.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(color("--text-strong"))
                                        .child("Sound Studio & Trimmer"),
                                ),
                        )
                        .child(
                            div()
                                .id("psb-trim-close-x")
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(28.))
                                .h(px(28.))
                                .rounded(px(6.))
                                .cursor_pointer()
                                .hover(|style| style.bg(color("--interactive-background-hover")))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    on_close_x(this, SoundboardUiAction::CloseEditor, window, cx);
                                }))
                                .child(icon("sb_close", 16., "--text-default")),
                        ),
                )
                // Scrollable Body so header and footer never clip off-screen.
                .child(
                    div()
                        .id("psb-trimmer-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(12.))
                                .px(px(18.))
                                .py(px(14.))
                                // Interactive waveform + precision steppers + preview/stop row.
                                .child(waveform)
                                .child(stepper_row)
                                .child(preview_row)
                                // Focusable Name input & Category picker + custom input.
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_start()
                                        .gap(px(12.))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap(px(4.))
                                                .flex_1()
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(color("--text-default"))
                                                        .child("Name"),
                                                )
                                                .child(
                                                    div()
                                                        .id("psb-trim-name-box")
                                                        .h(px(34.))
                                                        .px(px(9.))
                                                        .flex()
                                                        .items_center()
                                                        .rounded(px(7.))
                                                        .cursor_text()
                                                        .bg(color("--input-background-default"))
                                                        .border_1()
                                                        .border_color(color(
                                                            "--input-border-default",
                                                        ))
                                                        .hover(|style| {
                                                            style.border_color(color(
                                                                "--input-border-active",
                                                            ))
                                                        })
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            Editor::focus_on_padding(
                                                                &state.name_editor,
                                                                cx,
                                                            ),
                                                        )
                                                        .child(state.name_editor.clone()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap(px(5.))
                                                .flex_1()
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(color("--text-default"))
                                                        .child("Category"),
                                                )
                                                .child(category_picker)
                                                .child(
                                                    div()
                                                        .id("psb-trim-cat-box")
                                                        .h(px(28.))
                                                        .px(px(8.))
                                                        .flex()
                                                        .items_center()
                                                        .rounded(px(6.))
                                                        .cursor_text()
                                                        .bg(color("--input-background-default"))
                                                        .border_1()
                                                        .border_color(color(
                                                            "--input-border-default",
                                                        ))
                                                        .hover(|style| {
                                                            style.border_color(color(
                                                                "--input-border-active",
                                                            ))
                                                        })
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            Editor::focus_on_padding(
                                                                &state.category_editor,
                                                                cx,
                                                            ),
                                                        )
                                                        .child(state.category_editor.clone()),
                                                ),
                                        ),
                                )
                                // Emoji strip (+ Clear chip) & 10 accent color swatches.
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap(px(14.))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap(px(5.))
                                                .flex_1()
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(color("--text-default"))
                                                        .child("Emoji"),
                                                )
                                                .child(emoji_strip),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap(px(5.))
                                                .w(px(160.))
                                                .child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(color("--text-default"))
                                                        .child("Accent Color"),
                                                )
                                                .child(swatches),
                                        ),
                                )
                                // Gain + Fade In + Fade Out Studio Sliders.
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap(px(12.))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .child(render_studio_slider(
                                                    StudioSliderProps {
                                                        id: "psb-trim-gain",
                                                        target: SoundboardDragTarget::EditorGain,
                                                        label: "Volume Gain",
                                                        readout: format!(
                                                            "{}%",
                                                            (state.gain * 100.0).round() as u32
                                                        ),
                                                        ratio: (state.gain / 2.0).clamp(0.0, 1.0),
                                                        muted: false,
                                                        accent_rgb: accent,
                                                        bounds_map: gain_bounds,
                                                    },
                                                    move |this, r, window, cx| {
                                                        on_gain(
                                                            this,
                                                            TrimmerLocalEvent::SetGain(r * 2.0),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                    move |this, target, ratio, window, cx| {
                                                        on_drag_start_gain(
                                                            this,
                                                            SoundboardUiAction::BeginDrag {
                                                                target,
                                                                ratio,
                                                            },
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                    cx,
                                                )),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .child(render_studio_slider(
                                                    StudioSliderProps {
                                                        id: "psb-trim-fade-in",
                                                        target: SoundboardDragTarget::EditorFadeIn,
                                                        label: "Fade In",
                                                        readout: format!("{} ms", state.fade_in_ms),
                                                        ratio: (f32::from(state.fade_in_ms)
                                                            / 500.0)
                                                            .clamp(0.0, 1.0),
                                                        muted: false,
                                                        accent_rgb: accent,
                                                        bounds_map: fade_in_bounds,
                                                    },
                                                    move |this, r, window, cx| {
                                                        let ms = (r * 500.0).round() as u16;
                                                        on_fade_in(
                                                            this,
                                                            TrimmerLocalEvent::SetFadeIn(ms),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                    move |this, target, ratio, window, cx| {
                                                        on_drag_start_fade_in(
                                                            this,
                                                            SoundboardUiAction::BeginDrag {
                                                                target,
                                                                ratio,
                                                            },
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                    cx,
                                                )),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .child(render_studio_slider(
                                                    StudioSliderProps {
                                                        id: "psb-trim-fade-out",
                                                        target: SoundboardDragTarget::EditorFadeOut,
                                                        label: "Fade Out",
                                                        readout: format!(
                                                            "{} ms",
                                                            state.fade_out_ms
                                                        ),
                                                        ratio: (f32::from(state.fade_out_ms)
                                                            / 500.0)
                                                            .clamp(0.0, 1.0),
                                                        muted: false,
                                                        accent_rgb: accent,
                                                        bounds_map: fade_out_bounds,
                                                    },
                                                    move |this, r, window, cx| {
                                                        let ms = (r * 500.0).round() as u16;
                                                        on_fade_out(
                                                            this,
                                                            TrimmerLocalEvent::SetFadeOut(ms),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                    move |this, target, ratio, window, cx| {
                                                        on_drag_start_fade_out(
                                                            this,
                                                            SoundboardUiAction::BeginDrag {
                                                                target,
                                                                ratio,
                                                            },
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                    cx,
                                                )),
                                        ),
                                )
                                // Toggles & Hotkey recorder.
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(10.))
                                        .p(px(10.))
                                        .rounded(px(9.))
                                        .bg(color("--background-base-low"))
                                        .border_1()
                                        .border_color(color("--border-subtle"))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(8.))
                                                .child(
                                                    div()
                                                        .id("psb-trim-norm")
                                                        .px(px(9.))
                                                        .py(px(5.))
                                                        .rounded(px(6.))
                                                        .cursor_pointer()
                                                        .bg(if state.auto_normalize {
                                                            accent_rgba(accent, 0x33)
                                                        } else {
                                                            color("--background-mod-subtle")
                                                        })
                                                        .border_1()
                                                        .border_color(if state.auto_normalize {
                                                            accent_rgba(accent, 0xAA)
                                                        } else {
                                                            color("--border-subtle")
                                                        })
                                                        .text_size(px(11.))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(color("--text-strong"))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            |_, _, cx| {
                                                                cx.stop_propagation();
                                                            },
                                                        )
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                cx.stop_propagation();
                                                                on_norm(
                                                                    this,
                                                                    TrimmerLocalEvent::ToggleAutoNormalize,
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                        .child(if state.auto_normalize {
                                                            "Auto-Normalize: On"
                                                        } else {
                                                            "Auto-Normalize: Off"
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .id("psb-trim-loop")
                                                        .px(px(9.))
                                                        .py(px(5.))
                                                        .rounded(px(6.))
                                                        .cursor_pointer()
                                                        .bg(if state.loop_enabled {
                                                            accent_rgba(accent, 0x33)
                                                        } else {
                                                            color("--background-mod-subtle")
                                                        })
                                                        .border_1()
                                                        .border_color(if state.loop_enabled {
                                                            accent_rgba(accent, 0xAA)
                                                        } else {
                                                            color("--border-subtle")
                                                        })
                                                        .text_size(px(11.))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(color("--text-strong"))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            |_, _, cx| {
                                                                cx.stop_propagation();
                                                            },
                                                        )
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                cx.stop_propagation();
                                                                on_loop(
                                                                    this,
                                                                    TrimmerLocalEvent::ToggleLoop,
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                        .child(if state.loop_enabled {
                                                            "↻ Loop: On"
                                                        } else {
                                                            "↻ Loop: Off"
                                                        }),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.))
                                                .child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(color("--text-muted"))
                                                        .child("Hotkey"),
                                                )
                                                .child(
                                                    div()
                                                        .id("psb-trim-hk-record")
                                                        .px(px(9.))
                                                        .py(px(5.))
                                                        .rounded(px(6.))
                                                        .cursor_pointer()
                                                        .bg(if state.recording_hotkey {
                                                            rgba(0xED42_4533)
                                                        } else {
                                                            color("--background-base-lowest")
                                                        })
                                                        .border_1()
                                                        .border_color(if state.recording_hotkey {
                                                            rgba(0xED42_45FF)
                                                        } else {
                                                            color("--border-subtle")
                                                        })
                                                        .text_size(px(11.))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(color("--text-strong"))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            |_, _, cx| {
                                                                cx.stop_propagation();
                                                            },
                                                        )
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                cx.stop_propagation();
                                                                on_rec(
                                                                    this,
                                                                    TrimmerLocalEvent::ToggleRecordHotkey,
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                        .child(hotkey_text),
                                                )
                                                .when(state.hotkey.is_some(), |this| {
                                                    this.child(
                                                        div()
                                                            .id("psb-trim-hk-clear")
                                                            .px(px(7.))
                                                            .py(px(5.))
                                                            .rounded(px(6.))
                                                            .cursor_pointer()
                                                            .bg(color("--background-mod-subtle"))
                                                            .hover(|style| {
                                                                style.bg(color(
                                                                    "--interactive-background-hover",
                                                                ))
                                                            })
                                                            .text_size(px(11.))
                                                            .text_color(color("--text-muted"))
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                |_, _, cx| {
                                                                    cx.stop_propagation();
                                                                },
                                                            )
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    cx.stop_propagation();
                                                                    on_clr(
                                                                        this,
                                                                        TrimmerLocalEvent::ClearHotkey,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            ))
                                                            .child("Clear"),
                                                    )
                                                }),
                                        ),
                                )
                                // Optional hotkey conflict warning badge.
                                .when_some(hotkey_conflict, |this, conflict| {
                                    this.child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.))
                                            .px(px(10.))
                                            .py(px(6.))
                                            .rounded(px(7.))
                                            .bg(rgba(0xFAA6_1A26))
                                            .border_1()
                                            .border_color(rgba(0xFAA6_1AAA))
                                            .text_size(px(11.))
                                            .text_color(rgba(0xFEE7_5CFF))
                                            .child(icon("ob_warning", 14., "--text-default"))
                                            .child(format!(
                                                "Hotkey conflict with \"{}\" — choose a different combo.",
                                                conflict.owner_name
                                            )),
                                    )
                                }),
                        ),
                )
                // Fixed Footer actions (never pushed off-screen).
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(18.))
                        .py(px(12.))
                        .border_t_1()
                        .border_color(color("--border-subtle"))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .id("psb-trim-share")
                                        .px(px(11.))
                                        .py(px(7.))
                                        .rounded(px(7.))
                                        .cursor_pointer()
                                        .bg(color("--background-mod-subtle"))
                                        .hover(|style| {
                                            style.bg(color("--interactive-background-hover"))
                                        })
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(color("--text-default"))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            on_share(
                                                this,
                                                SoundboardUiAction::OpenSharePicker(
                                                    share_id.clone(),
                                                ),
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child("Share to Friend…"),
                                )
                                .child(
                                    div()
                                        .id("psb-trim-delete")
                                        .px(px(11.))
                                        .py(px(7.))
                                        .rounded(px(7.))
                                        .cursor_pointer()
                                        .bg(rgba(0xED42_4522))
                                        .hover(|style| style.bg(rgba(0xED42_4544)))
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgba(0xED42_45FF))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            on_delete(
                                                this,
                                                SoundboardUiAction::Delete(delete_id.clone()),
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child("Delete"),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .id("psb-trim-cancel")
                                        .px(px(14.))
                                        .py(px(7.))
                                        .rounded(px(7.))
                                        .cursor_pointer()
                                        .bg(color("--background-mod-subtle"))
                                        .hover(|style| {
                                            style.bg(color("--interactive-background-hover"))
                                        })
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(color("--text-default"))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            on_cancel(
                                                this,
                                                SoundboardUiAction::CloseEditor,
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child("Cancel"),
                                )
                                .child(
                                    div()
                                        .id("psb-trim-save")
                                        .px(px(16.))
                                        .py(px(7.))
                                        .rounded(px(7.))
                                        .cursor_pointer()
                                        .bg(rgba(0x5865_F2FF))
                                        .hover(|style| style.bg(rgba(0x4752_C4FF)))
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(gpui::white())
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            let raw_name =
                                                save_name_editor.read(cx).text().to_owned();
                                            let trimmed_name = raw_name.trim();
                                            let raw_cat =
                                                save_cat_editor.read(cx).text().to_owned();
                                            let trimmed_cat = raw_cat.trim();
                                            let final_cat = if trimmed_cat.is_empty() {
                                                save_fallback_category.clone()
                                            } else {
                                                trimmed_cat.to_owned()
                                            };
                                            let draft = PrivateSoundEditDraft {
                                                id: save_id.clone(),
                                                name: if trimmed_name.is_empty() {
                                                    "Untitled Sound".to_owned()
                                                } else {
                                                    trimmed_name.to_owned()
                                                },
                                                emoji: save_emoji.clone(),
                                                accent_color: save_accent,
                                                category: final_cat,
                                                trim_start_ms: save_start,
                                                trim_end_ms: save_end,
                                                fade_in_ms: save_fade_in,
                                                fade_out_ms: save_fade_out,
                                                gain: save_gain,
                                                auto_normalize: save_norm,
                                                loop_enabled: save_loop,
                                                hotkey: save_hotkey.clone(),
                                            };
                                            on_save(
                                                this,
                                                SoundboardUiAction::SaveEdit(draft),
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child("Save"),
                                ),
                        ),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{TrimHandle, clamp_trim_range, format_duration_tenths, ms_to_ratio, px_to_ms};

    #[test]
    fn ms_to_ratio_handles_zero_and_clamps() {
        assert_eq!(ms_to_ratio(500, 0), 0.0);
        assert_eq!(ms_to_ratio(0, 4000), 0.0);
        assert!((ms_to_ratio(1000, 4000) - 0.25).abs() < 1e-6);
        assert_eq!(ms_to_ratio(9000, 4000), 1.0);
    }

    #[test]
    fn format_duration_tenths_rounds_cleanly() {
        assert_eq!(format_duration_tenths(0), "0:00.0");
        assert_eq!(format_duration_tenths(5200), "0:05.2");
        assert_eq!(format_duration_tenths(59_950), "1:00.0");
        assert_eq!(format_duration_tenths(65_200), "1:05.2");
    }

    #[test]
    fn px_to_ms_converts_and_clamps() {
        assert_eq!(px_to_ms(-10.0, 200.0, 4000), 0);
        assert_eq!(px_to_ms(0.0, 200.0, 4000), 0);
        assert_eq!(px_to_ms(100.0, 200.0, 4000), 2000);
        assert_eq!(px_to_ms(300.0, 200.0, 4000), 4000);
        assert_eq!(px_to_ms(50.0, 0.0, 4000), 0);
        assert_eq!(px_to_ms(f32::NAN, 200.0, 4000), 0);
        assert_eq!(px_to_ms(50.0, 200.0, 0), 0);
    }

    #[test]
    fn clamp_trim_range_respects_min_gap_and_bounds() {
        assert_eq!(
            clamp_trim_range(TrimHandle::Start, 500, 0, 4000, 4000),
            (500, 4000)
        );
        assert_eq!(
            clamp_trim_range(TrimHandle::Start, 3990, 0, 4000, 4000),
            (3950, 4000)
        );
        assert_eq!(
            clamp_trim_range(TrimHandle::End, 1200, 1000, 4000, 4000),
            (1000, 1200)
        );
        assert_eq!(
            clamp_trim_range(TrimHandle::End, 900, 1000, 4000, 4000),
            (1000, 1050)
        );
        assert_eq!(
            clamp_trim_range(TrimHandle::End, 9000, 1000, 4000, 4000),
            (1000, 4000)
        );
        assert_eq!(clamp_trim_range(TrimHandle::Start, 100, 0, 0, 0), (0, 0));
    }
}
