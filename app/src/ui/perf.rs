//! Centralized GPU, animation frame-pacing, and texture budget settings + lightweight Perf HUD telemetry.
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const STORAGE_KEY: &str = "ui.performance";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnimationFpsCap {
    Fps30 = 0,
    #[default]
    Fps60 = 1,
    Native = 2,
    Fps20 = 3,
    StaticPoster = 4,
}

impl AnimationFpsCap {
    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Fps30,
            2 => Self::Native,
            3 => Self::Fps20,
            4 => Self::StaticPoster,
            _ => Self::Fps60,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnfocusedPolicy {
    #[default]
    ReduceFps15 = 0,
    Pause = 1,
    Full = 2,
}

impl UnfocusedPolicy {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Pause,
            2 => Self::Full,
            _ => Self::ReduceFps15,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextureBudget {
    #[default]
    Balanced = 0,
    LowVram = 1,
}

impl TextureBudget {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::LowVram,
            _ => Self::Balanced,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PerfSettings {
    pub fps_cap: AnimationFpsCap,
    pub unfocused: UnfocusedPolicy,
    pub budget: TextureBudget,
    pub perf_hud: bool,
    pub tier_mode: crate::hardware::PerfTierMode,
    pub static_posters: bool,
}

static FPS_CAP: AtomicU8 = AtomicU8::new(AnimationFpsCap::Fps60 as u8);
static UNFOCUSED: AtomicU8 = AtomicU8::new(UnfocusedPolicy::ReduceFps15 as u8);
static BUDGET: AtomicU8 = AtomicU8::new(TextureBudget::Balanced as u8);
static PERF_HUD: AtomicBool = AtomicBool::new(false);
static STATIC_POSTERS: AtomicBool = AtomicBool::new(false);

static PAINT_FPS: AtomicU32 = AtomicU32::new(0);
static FRAME_US: AtomicU64 = AtomicU64::new(0);
static PAINT_COUNT: AtomicU32 = AtomicU32::new(0);
static GIF_TILES_ACTIVE: AtomicU32 = AtomicU32::new(0);
static GIF_TILES_BYTES: AtomicU64 = AtomicU64::new(0);
static NAMEPLATES_ACTIVE: AtomicU32 = AtomicU32::new(0);
static NAMEPLATES_BYTES: AtomicU64 = AtomicU64::new(0);
static IMAGE_CACHE_BYTES: AtomicU64 = AtomicU64::new(0);

static PAINT_WINDOW: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

pub(super) fn load_from_storage() {
    let raw = crate::storage::get(STORAGE_KEY);
    let has_saved = raw.is_some();
    let settings: PerfSettings = raw
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    apply_atomics(settings);
    if has_saved {
        crate::hardware::set_mode_in_memory(settings.tier_mode);
    }
}

fn apply_atomics(s: PerfSettings) {
    FPS_CAP.store(s.fps_cap as u8, Ordering::Relaxed);
    UNFOCUSED.store(s.unfocused as u8, Ordering::Relaxed);
    BUDGET.store(s.budget as u8, Ordering::Relaxed);
    STATIC_POSTERS.store(s.static_posters, Ordering::Relaxed);
    if PERF_HUD.swap(s.perf_hud, Ordering::Relaxed) != s.perf_hud {
        PAINT_COUNT.store(0, Ordering::Relaxed);
        PAINT_FPS.store(0, Ordering::Relaxed);
        FRAME_US.store(0, Ordering::Relaxed);
        if let Ok(mut start) = PAINT_WINDOW.lock() {
            *start = None;
        }
    }
}

pub(super) fn current() -> PerfSettings {
    PerfSettings {
        fps_cap: AnimationFpsCap::from_u8(FPS_CAP.load(Ordering::Relaxed)),
        unfocused: UnfocusedPolicy::from_u8(UNFOCUSED.load(Ordering::Relaxed)),
        budget: TextureBudget::from_u8(BUDGET.load(Ordering::Relaxed)),
        perf_hud: PERF_HUD.load(Ordering::Relaxed),
        tier_mode: crate::hardware::mode(),
        static_posters: STATIC_POSTERS.load(Ordering::Relaxed),
    }
}

pub(super) fn set(settings: PerfSettings) {
    apply_atomics(settings);
    crate::hardware::set_mode(settings.tier_mode);
    if let Ok(val) = serde_json::to_value(settings) {
        crate::storage::set(STORAGE_KEY, val);
    }
}

pub(super) fn low_vram() -> bool {
    TextureBudget::from_u8(BUDGET.load(Ordering::Relaxed)) == TextureBudget::LowVram
        || crate::hardware::effective_tier() == crate::hardware::PerfTier::LowSpec
}

/// True when animated banners, GIFs, effects, and nameplates should render static posters to save CPU/GPU.
pub(super) fn static_posters() -> bool {
    STATIC_POSTERS.load(Ordering::Relaxed)
        || AnimationFpsCap::from_u8(FPS_CAP.load(Ordering::Relaxed))
            == AnimationFpsCap::StaticPoster
}

/// Records GPU specs from GPUI into `crate::hardware` once for automatic iGPU/low-VRAM tier classification.
pub(super) fn report_window_gpu(window: &gpui::Window) {
    static GPU_REPORTED: AtomicBool = AtomicBool::new(false);
    if GPU_REPORTED.load(Ordering::Relaxed) {
        return;
    }
    if let Some(gpu) = window.gpu_specs() {
        crate::hardware::set_gpu_info(&gpu.device_name, None);
        GPU_REPORTED.store(true, Ordering::Relaxed);
    }
}

pub(super) fn hud_enabled() -> bool {
    PERF_HUD.load(Ordering::Relaxed)
}

/// Minimum frame interval for animation schedulers.
/// Returns `None` when animations should pause completely (window minimized/hidden/occluded, static poster mode, or unfocused + Pause).
pub(super) fn min_frame_interval(window_focused: bool, window_visible: bool) -> Option<Duration> {
    if !window_visible || static_posters() {
        return None;
    }
    let hw_budgets = crate::hardware::budgets();
    if !window_focused {
        match UnfocusedPolicy::from_u8(UNFOCUSED.load(Ordering::Relaxed)) {
            UnfocusedPolicy::Pause => return None,
            UnfocusedPolicy::ReduceFps15 => {
                if hw_budgets.static_posters_on_idle {
                    return None;
                }
                return Some(Duration::from_millis(67));
            }
            UnfocusedPolicy::Full => {}
        }
    }
    let user_cap = match AnimationFpsCap::from_u8(FPS_CAP.load(Ordering::Relaxed)) {
        AnimationFpsCap::StaticPoster => return None,
        AnimationFpsCap::Fps20 => Duration::from_millis(50),
        AnimationFpsCap::Fps30 => Duration::from_millis(33),
        AnimationFpsCap::Fps60 => Duration::from_millis(16),
        AnimationFpsCap::Native => Duration::ZERO,
    };
    let tier_floor = Duration::from_millis(hw_budgets.default_fps_cap_ms);
    Some(user_cap.max(if tier_floor > Duration::from_millis(16) {
        tier_floor
    } else {
        Duration::ZERO
    }))
}

/// DPI-aware maximum pixel dimensions for animated/static banners before GPU texture upload.
pub(super) fn max_banner_pixels(scale: f32) -> (u32, u32) {
    let s = scale.clamp(1.0, 2.5);
    if low_vram() {
        (
            ((480.0 * s).round() as u32).clamp(300, 640),
            ((190.0 * s).round() as u32).clamp(105, 260),
        )
    } else {
        (
            ((640.0 * s).round() as u32).clamp(360, 960),
            ((260.0 * s).round() as u32).clamp(120, 400),
        )
    }
}

/// DPI-aware maximum pixel side for avatars before GPU texture upload.
#[allow(dead_code)]
pub(super) fn max_avatar_pixels(scale: f32) -> u32 {
    let s = scale.clamp(1.0, 2.5);
    if low_vram() {
        ((96.0 * s).round() as u32).clamp(64, 128)
    } else {
        ((128.0 * s).round() as u32).clamp(80, 256)
    }
}

pub(super) fn record_paint_frame() {
    if !hud_enabled() {
        return;
    }

    let now = Instant::now();
    if let Ok(mut guard) = PAINT_WINDOW.try_lock() {
        match *guard {
            None => {
                *guard = Some(now);
            }
            Some(start) => {
                let count = PAINT_COUNT
                    .fetch_add(1, Ordering::Relaxed)
                    .saturating_add(1);
                let elapsed = now.saturating_duration_since(start);
                if elapsed >= Duration::from_secs(1) {
                    let fps = ((count as f64) / elapsed.as_secs_f64()).round() as u32;
                    PAINT_FPS.store(fps, Ordering::Relaxed);
                    FRAME_US.store(
                        (elapsed.as_micros() / u128::from(count)) as u64,
                        Ordering::Relaxed,
                    );
                    PAINT_COUNT.store(0, Ordering::Relaxed);
                    *guard = Some(now);
                }
            }
        }
    }
}

pub(super) fn set_gif_tiles_stats(active: u32, bytes: u64) {
    GIF_TILES_ACTIVE.store(active, Ordering::Relaxed);
    GIF_TILES_BYTES.store(bytes, Ordering::Relaxed);
}

pub(super) fn set_nameplates_stats(active: u32, bytes: u64) {
    NAMEPLATES_ACTIVE.store(active, Ordering::Relaxed);
    NAMEPLATES_BYTES.store(bytes, Ordering::Relaxed);
}

pub(super) fn set_image_cache_bytes(bytes: u64) {
    IMAGE_CACHE_BYTES.store(bytes, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug)]
pub(super) struct HudSnapshot {
    pub fps: u32,
    pub active_animations: u32,
    pub texture_mb: f64,
}

pub(super) fn hud_snapshot() -> HudSnapshot {
    let total_bytes = GIF_TILES_BYTES.load(Ordering::Relaxed)
        + NAMEPLATES_BYTES.load(Ordering::Relaxed)
        + IMAGE_CACHE_BYTES.load(Ordering::Relaxed);
    HudSnapshot {
        fps: PAINT_FPS.load(Ordering::Relaxed),
        active_animations: GIF_TILES_ACTIVE.load(Ordering::Relaxed)
            + NAMEPLATES_ACTIVE.load(Ordering::Relaxed),
        texture_mb: total_bytes as f64 / (1024.0 * 1024.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn min_frame_interval_respects_visibility_focus_and_caps() {
        crate::hardware::set_test_tier(Some(crate::hardware::PerfTier::Balanced));
        apply_atomics(PerfSettings {
            fps_cap: AnimationFpsCap::Fps60,
            unfocused: UnfocusedPolicy::ReduceFps15,
            budget: TextureBudget::Balanced,
            perf_hud: false,
            tier_mode: crate::hardware::PerfTierMode::Balanced,
            static_posters: false,
        });
        assert_eq!(min_frame_interval(true, false), None);
        assert_eq!(min_frame_interval(false, false), None);
        assert_eq!(
            min_frame_interval(true, true),
            Some(Duration::from_millis(16))
        );
        assert_eq!(
            min_frame_interval(false, true),
            Some(Duration::from_millis(67))
        );

        apply_atomics(PerfSettings {
            fps_cap: AnimationFpsCap::Fps30,
            unfocused: UnfocusedPolicy::Pause,
            budget: TextureBudget::LowVram,
            perf_hud: true,
            tier_mode: crate::hardware::PerfTierMode::Balanced,
            static_posters: false,
        });
        assert_eq!(min_frame_interval(false, true), None);
        assert_eq!(
            min_frame_interval(true, true),
            Some(Duration::from_millis(33))
        );
        let (bw, bh) = max_banner_pixels(2.0);
        assert!(bw <= 640 && bh <= 260);
        assert!(max_avatar_pixels(2.0) <= 128);

        crate::hardware::set_test_tier(Some(crate::hardware::PerfTier::LowSpec));
        apply_atomics(PerfSettings {
            fps_cap: AnimationFpsCap::Fps60,
            unfocused: UnfocusedPolicy::ReduceFps15,
            budget: TextureBudget::Balanced,
            perf_hud: false,
            tier_mode: crate::hardware::PerfTierMode::LowSpec,
            static_posters: false,
        });
        assert_eq!(
            min_frame_interval(true, true),
            Some(Duration::from_millis(50))
        );
        assert_eq!(min_frame_interval(false, true), None);

        apply_atomics(PerfSettings {
            fps_cap: AnimationFpsCap::StaticPoster,
            unfocused: UnfocusedPolicy::ReduceFps15,
            budget: TextureBudget::LowVram,
            perf_hud: false,
            tier_mode: crate::hardware::PerfTierMode::LowSpec,
            static_posters: true,
        });
        assert_eq!(min_frame_interval(true, true), None);

        apply_atomics(PerfSettings::default());
        crate::hardware::set_test_tier(None);
    }
}

impl super::Root {
    pub(super) fn perf_hud_layer(&self, window: &gpui::Window) -> Option<gpui::AnyElement> {
        use gpui::{InteractiveElement, IntoElement, ParentElement, Styled, div, px, rgba};
        if crate::storage::is_capture_run() {
            return None;
        }
        report_window_gpu(window);
        self.poll_os_app_icon_sync(window);
        if !hud_enabled() {
            return None;
        }
        record_paint_frame();
        let snap = hud_snapshot();
        // Keep DXGI device queries and string formatting out of the paint loop.
        thread_local! {
            static LABEL: std::cell::RefCell<Option<(u64, Instant, gpui::SharedString)>> = const { std::cell::RefCell::new(None) };
        }
        let label = LABEL.with_borrow_mut(|cached| {
            let id = window.window_handle().window_id().as_u64();
            if let Some((last, at, label)) = cached.as_ref()
                && *last == id
                && at.elapsed() < Duration::from_millis(500)
            {
                return label.clone();
            }
            let device = window
                .gpu_specs()
                .map(|gpu| {
                    crate::hardware::set_gpu_info(&gpu.device_name, None);
                    gpu.device_name
                })
                .unwrap_or_else(|| "GPU unavailable".into());
            let label = gpui::SharedString::from(format!(
                "{} FPS  ·  {:.1} ms  ·  {}  ·  {} anim  ·  {:.1} MB cache",
                snap.fps,
                FRAME_US.load(Ordering::Relaxed) as f64 / 1000.,
                device,
                snap.active_animations,
                snap.texture_mb
            ));
            *cached = Some((id, Instant::now(), label.clone()));
            label
        });
        Some(
            div()
                .id("perf-hud-pill")
                .absolute()
                .top(px(38.))
                .left(px(80.))
                .px(px(10.))
                .py(px(4.))
                .rounded(px(12.))
                .whitespace_nowrap()
                .bg(rgba(0x111214cc))
                .border_1()
                .border_color(rgba(0xffffff22))
                .text_size(px(11.))
                .font_weight(gpui::FontWeight(600.))
                .text_color(rgba(0xdbe0e8ff))
                .child(label)
                .into_any_element(),
        )
    }

    pub(super) fn performance_gpu_section(&self, cx: &mut gpui::Context<Self>) -> gpui::AnyElement {
        use gpui::{
            InteractiveElement, IntoElement, ParentElement, SharedString,
            StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
        };
        let s = current();
        let hw = crate::hardware::profile();
        let eff_tier = crate::hardware::effective_tier();
        let hw_summary = gpui::SharedString::from(format!(
            "{}  ·  Active tier: {}",
            hw.summary(),
            eff_tier.label()
        ));
        let denoise_note = crate::hardware::recommend_lightweight_denoise();
        let static_posters_switch = super::settings::render::plain_switch(
            "perf-static-posters-switch".into(),
            s.static_posters,
            |_, on| {
                let mut next = current();
                next.static_posters = on;
                set(next);
            },
            cx,
        );
        let hud_switch = super::settings::render::plain_switch(
            "perf-hud-switch".into(),
            s.perf_hud,
            |_, on| {
                let mut next = current();
                next.perf_hud = on;
                set(next);
            },
            cx,
        );
        let pill = |id: &'static str,
                    label: &'static str,
                    active: bool,
                    on_click: Box<
            dyn Fn(&mut super::Root, &mut gpui::Context<super::Root>) + 'static,
        >| {
            div()
                .id(SharedString::from(id))
                .cursor_pointer()
                .px(px(10.))
                .py(px(6.))
                .rounded(px(6.))
                .border_1()
                .border_color(if active {
                    super::color("--background-brand")
                } else {
                    super::color("--border-subtle")
                })
                .bg(if active {
                    super::color("--background-brand")
                } else {
                    super::color("--background-mod-subtle")
                })
                .text_size(px(12.))
                .font_weight(gpui::FontWeight(600.))
                .text_color(if active {
                    gpui::white().into()
                } else {
                    super::color("--text-strong")
                })
                .whitespace_nowrap()
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    on_click(this, cx);
                    cx.notify();
                }))
        };

        div()
            .mt(px(20.))
            .p(px(16.))
            .rounded(px(12.))
            .border_1()
            .border_color(super::color("--border-normal"))
            .bg(super::settings::client_theme::solid("--background-base-lower"))
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .text_size(px(16.))
                    .font_weight(gpui::FontWeight(600.))
                    .text_color(super::color("--text-strong"))
                    .child("Performance & GPU"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(gpui::FontWeight(500.))
                                    .text_color(super::color("--text-strong"))
                                    .child("Hardware Profile"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(super::color("--text-subtle"))
                                    .child(hw_summary),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(pill(
                                "perf-tier-auto",
                                crate::hardware::PerfTierMode::Auto.label(),
                                s.tier_mode == crate::hardware::PerfTierMode::Auto,
                                Box::new(move |_, _| {
                                    let mut next = current();
                                    next.tier_mode = crate::hardware::PerfTierMode::Auto;
                                    set(next);
                                }),
                            ))
                            .child(pill(
                                "perf-tier-low",
                                crate::hardware::PerfTierMode::LowSpec.label(),
                                s.tier_mode == crate::hardware::PerfTierMode::LowSpec,
                                Box::new(move |_, _| {
                                    let mut next = current();
                                    next.tier_mode = crate::hardware::PerfTierMode::LowSpec;
                                    set(next);
                                }),
                            ))
                            .child(pill(
                                "perf-tier-balanced",
                                crate::hardware::PerfTierMode::Balanced.label(),
                                s.tier_mode == crate::hardware::PerfTierMode::Balanced,
                                Box::new(move |_, _| {
                                    let mut next = current();
                                    next.tier_mode = crate::hardware::PerfTierMode::Balanced;
                                    set(next);
                                }),
                            ))
                            .child(pill(
                                "perf-tier-high",
                                crate::hardware::PerfTierMode::High.label(),
                                s.tier_mode == crate::hardware::PerfTierMode::High,
                                Box::new(move |_, _| {
                                    let mut next = current();
                                    next.tier_mode = crate::hardware::PerfTierMode::High;
                                    set(next);
                                }),
                            )),
                    ),
            )
            .when(denoise_note, |el| {
                el.child(
                    div()
                        .text_size(px(12.))
                        .text_color(super::color("--text-subtle"))
                        .child("Tip: Constrained CPU detected. Lightweight RNNoise 2.0 is recommended over DeepFilterNet 3 / Hybrid Adaptive in Voice settings."),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(gpui::FontWeight(500.))
                                    .text_color(super::color("--text-strong"))
                                    .child("Animation Frame Rate Cap"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(super::color("--text-subtle"))
                                    .child("Cap animated avatars, banners, and nameplates to save GPU on high-Hz displays."),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(pill(
                                "perf-fps-20",
                                "20 FPS",
                                s.fps_cap == AnimationFpsCap::Fps20,
                                Box::new(move |_, _| {
                                    let mut next = current();
                                    next.fps_cap = AnimationFpsCap::Fps20;
                                    set(next);
                                }),
                            ))
                            .child(pill(
                                "perf-fps-30",
                                "30 FPS",
                                s.fps_cap == AnimationFpsCap::Fps30,
                                Box::new(move |_, _| {
                                    let mut next = current();
                                    next.fps_cap = AnimationFpsCap::Fps30;
                                    set(next);
                                }),
                            ))
                            .child(pill(
                                "perf-fps-60",
                                "60 FPS",
                                s.fps_cap == AnimationFpsCap::Fps60,
                                Box::new(move |_, _| {
                                    let mut next = current();
                                    next.fps_cap = AnimationFpsCap::Fps60;
                                    set(next);
                                }),
                            ))
                            .child(pill(
                                "perf-fps-native",
                                "Native",
                                s.fps_cap == AnimationFpsCap::Native,
                                Box::new(move |_, _| {
                                    let mut next = current();
                                    next.fps_cap = AnimationFpsCap::Native;
                                    set(next);
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(gpui::FontWeight(500.))
                                    .text_color(super::color("--text-strong"))
                                    .child("Unfocused Window Behavior"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(super::color("--text-subtle"))
                                    .child("Reduce or pause cosmetic animations while gaming or in another app."),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(6.))
                            .child(pill(
                                "perf-unfocused-15",
                                "Reduce FPS (15)",
                                s.unfocused == UnfocusedPolicy::ReduceFps15,
                                Box::new(move |_, _| {
                                    let mut next = current();
                                    next.unfocused = UnfocusedPolicy::ReduceFps15;
                                    set(next);
                                }),
                            ))
                            .child(pill(
                                "perf-unfocused-pause",
                                "Pause",
                                s.unfocused == UnfocusedPolicy::Pause,
                                Box::new(move |_, _| {
                                    let mut next = current();
                                    next.unfocused = UnfocusedPolicy::Pause;
                                    set(next);
                                }),
                            ))
                            .child(pill(
                                "perf-unfocused-full",
                                "Full Speed",
                                s.unfocused == UnfocusedPolicy::Full,
                                Box::new(move |_, _| {
                                    let mut next = current();
                                    next.unfocused = UnfocusedPolicy::Full;
                                    set(next);
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(gpui::FontWeight(500.))
                                    .text_color(super::color("--text-strong"))
                                    .child("Texture Memory Budget"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(super::color("--text-subtle"))
                                    .child("Low VRAM downscales animated banners/avatars more aggressively."),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(6.))
                            .child(pill(
                                "perf-vram-bal",
                                "Balanced",
                                s.budget == TextureBudget::Balanced,
                                Box::new(move |_, _| {
                                    let mut next = current();
                                    next.budget = TextureBudget::Balanced;
                                    set(next);
                                }),
                            ))
                            .child(pill(
                                "perf-vram-low",
                                "Low VRAM",
                                s.budget == TextureBudget::LowVram,
                                Box::new(move |_, _| {
                                    let mut next = current();
                                    next.budget = TextureBudget::LowVram;
                                    set(next);
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(gpui::FontWeight(500.))
                                    .text_color(super::color("--text-strong"))
                                    .child("Static Posters Only"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(super::color("--text-subtle"))
                                    .child("Pause banners, GIFs, effects, and nameplates on their first frame for minimal CPU/GPU use."),
                            ),
                    )
                    .child(static_posters_switch),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(gpui::FontWeight(500.))
                                    .text_color(super::color("--text-strong"))
                                    .child("Compact Performance HUD"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(super::color("--text-subtle"))
                                    .child("See frame rate, frame time, graphics card, animated tiles and image memory."),
                            ),
                    )
                    .child(
                        hud_switch,
                    ),
            )
            .child(div().flex().flex_wrap().items_center().justify_between().gap(px(12.))
                .child(div().text_size(px(12.)).text_color(super::color("--text-subtle"))
                    .child("Free memory used by images that are off screen. Visible images stay loaded."))
                .child(pill("perf-clear-cache", "Clear Image Cache", false, Box::new(|this, cx| {
                    let bytes = super::image_cache::clear_unused(cx);
                    this.put_app_toast(format!("Image cache cleared. {:.2} MB freed.", bytes as f64 / 1048576.), true, cx);
                }))))
            .into_any_element()
    }
}
