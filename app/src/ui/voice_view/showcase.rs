//! Focused Participant Showcase: Discord-native elevated identity hero & balanced info/controls
//! panel for non-media guild voice focus, with full Profile Theme parity, real badge icons,
//! thought-bubble custom status, click-through Profile Frames & animated Profile Effects,
//! plus the focused header and participant cycling helpers.
//!
//! Boundary: this module owns ONLY the focused header and central participant showcase card.
//! The bottom participant switcher strip and Invite/Activity bar belong to `chrome.rs`.

use super::contract::{self, ActivityKind, CosmeticsSummary, FocusedParticipantData, RoleChip};
use super::{Participant, Root, Side, TileKind, Tip, color, icon, mid, mid_icon};
use crate::parity::Parity;
use crate::ui::full_profile::StatusBubbleOptions;
use crate::ui::member_avatars::{AvatarOptions, Size};
use crate::ui::menu_slider::{self, MenuSliderConfig, ThemePalette};
use crate::ui::profile_effects::Surface as EffectSurface;
use crate::ui::profile_frames::{Anchor, Frame, FrameSurface};
use crate::ui::profile_theme::ProfileTheme;
use dc_state::{Id, RoleColors};
use dc_tokens::Theme;
use gpui::{
    AnyElement, Context, FontWeight, IntoElement, ObjectFit, Rgba, ScrollHandle, SharedString,
    Window, div, hsla, img, linear_color_stop, linear_gradient, point, prelude::*, px, rgb, rgba,
};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Minimum viewport width where the showcase splits into a balanced 2-column layout.
pub(super) const TWO_COL_MIN_WIDTH: f32 = 980.;
/// Maximum number of role pills shown before collapsing the remainder into `+N`.
const MAX_VISIBLE_ROLES: usize = 8;
/// Character threshold beyond which a bio shows an inline expand/collapse toggle.
const BIO_COLLAPSE_CHARS: usize = 180;
/// Unique avatar/banner isolation scope preventing frame cache collisions with grid/strip tiles.
const SHOWCASE_SCOPE: &str = "voice-showcase-hero";

/// Persisted UI state for the Focused Participant Showcase, stored on `voice_view::State`.
#[derive(Default)]
pub(super) struct ShowcaseState {
    pub(super) scroll: ScrollHandle,
    pub(super) bio_expanded_for: Option<Id>,
}

/// Pure, deterministic layout metrics for the showcase card at a given viewport size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ShowcaseLayout {
    pub(super) two_column: bool,
    pub(super) scrollable: bool,
    pub(super) pad_x: f32,
    pub(super) pad_y: f32,
    pub(super) card_width: f32,
    pub(super) card_height: f32,
    pub(super) hero_width: f32,
    pub(super) info_width: f32,
    pub(super) banner_height: f32,
    pub(super) avatar_px: f32,
}

impl ShowcaseLayout {
    fn avatar_size(self) -> Size {
        if self.avatar_px >= 120. {
            Size::Modal
        } else {
            Size::ModalCompact
        }
    }
}

/// Safe-zone margins reserved around the framed column so outer crests/staples never clip
/// into the header, bottom strip, or right-column interactive pills.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct FrameSafeMargins {
    pub(super) top: f32,
    pub(super) bottom: f32,
    pub(super) side: f32,
    pub(super) inner_bottom_pad: f32,
}

/// Computes bounded safe margins for a `Profile Frame` scaled to `frame_width`.
pub(super) fn compute_frame_safe_margins(
    frame: Option<&Frame>,
    frame_width: f32,
    avail_w: f32,
    avail_h: f32,
) -> FrameSafeMargins {
    let Some(frame) = frame else {
        return FrameSafeMargins::default();
    };
    let scale = frame.scale(frame_width.max(1.));
    let top = (frame.overflow_top.max(0.) * scale).clamp(0., (avail_h * 0.18).min(72.));
    let bottom = (frame.overflow_bottom.max(0.) * scale).clamp(0., (avail_h * 0.14).min(48.));
    let side = (frame.overflow_horizontal.max(0.) * scale).clamp(0., (avail_w * 0.08).min(36.));
    let has_front_bottom = frame
        .layers
        .iter()
        .any(|layer| layer.front && layer.anchor == Anchor::Bottom);
    FrameSafeMargins {
        top,
        bottom,
        side,
        inner_bottom_pad: if has_front_bottom { 18. } else { 0. },
    }
}

/// Computes a compact, balanced Discord-native showcase layout:
/// - `width >= 980.`: 2-column modal (`<= 960x540`, portrait hero `330..=380`)
/// - `width < 980.`: single-column scrollable card (`<= 620x680`)
pub(super) fn compute_showcase_layout(width: f32, height: f32) -> ShowcaseLayout {
    let w = width.max(1.);
    let h = height.max(1.);
    let two_column = w >= TWO_COL_MIN_WIDTH;
    let pad_x = if w < 600. {
        12.
    } else if w < TWO_COL_MIN_WIDTH {
        20.
    } else {
        28.
    };
    let pad_y = if h < 520. { 12. } else { 18. };
    let avail_w = (w - pad_x * 2.).max(1.);
    let avail_h = (h - pad_y * 2.).max(1.);

    if two_column {
        let card_width = avail_w.min(960.);
        let hero_width = (card_width * 0.39).clamp(330., 380.).min(card_width);
        let info_width = (card_width - hero_width).max(1.);
        let card_height = avail_h.min(580.);
        let banner_height = (card_height * 0.27).clamp(112., 144.);
        let avatar_px = if card_height >= 480. && hero_width >= 364. {
            120.
        } else {
            96.
        };
        ShowcaseLayout {
            two_column: true,
            scrollable: h < 460.,
            pad_x,
            pad_y,
            card_width,
            card_height,
            hero_width,
            info_width,
            banner_height,
            avatar_px,
        }
    } else {
        let card_width = avail_w.min(620.);
        let card_height = avail_h.min(680.);
        let compact = w < 520. || h < 460.;
        let banner_height = if compact { 104. } else { 136. };
        let avatar_px = if compact { 96. } else { 120. };
        ShowcaseLayout {
            two_column: false,
            scrollable: true,
            pad_x,
            pad_y,
            card_width,
            card_height,
            hero_width: card_width,
            info_width: card_width,
            banner_height,
            avatar_px,
        }
    }
}

/// Complete resolved color palette for the Showcase card, providing 1:1 parity with
/// Discord's profile popout / full profile theme system and crisp fallback when unthemed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ShowcasePalette {
    pub(super) themed: bool,
    pub(super) is_light: bool,
    pub(super) rim_top: Rgba,
    pub(super) rim_bottom: Rgba,
    pub(super) grad_top: Rgba,
    pub(super) grad_bottom: Rgba,
    pub(super) info_wash: Rgba,
    pub(super) avatar_cutout: Rgba,
    pub(super) panel_bg: Rgba,
    pub(super) panel_hover: Rgba,
    pub(super) panel_border: Rgba,
    pub(super) divider: Rgba,
    pub(super) pill_bg: Rgba,
    pub(super) pill_border: Rgba,
    pub(super) text_strong: Rgba,
    pub(super) text_default: Rgba,
    pub(super) text_subtle: Rgba,
    pub(super) text_muted: Rgba,
    pub(super) cta_bg: Rgba,
    pub(super) cta_hover: Rgba,
    pub(super) cta_active: Rgba,
    pub(super) cta_fg: Rgba,
    pub(super) cta_border: Rgba,
    pub(super) btn_bg: Rgba,
    pub(super) btn_hover: Rgba,
    pub(super) btn_active: Rgba,
    pub(super) btn_fg: Rgba,
    pub(super) btn_border: Rgba,
    pub(super) link_color: Rgba,
    pub(super) red_bg: Rgba,
    pub(super) red_hover: Rgba,
    pub(super) red_fg: Rgba,
    pub(super) red_border: Rgba,
    pub(super) green_bg: Rgba,
    pub(super) green_hover: Rgba,
    pub(super) green_fg: Rgba,
    pub(super) green_border: Rgba,
}

fn mix_rgba(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let w = t.clamp(0., 1.);
    Rgba {
        r: a.r + (b.r - a.r) * w,
        g: a.g + (b.g - a.g) * w,
        b: a.b + (b.b - a.b) * w,
        a: a.a + (b.a - a.a) * w,
    }
}

/// Pure palette builder (safe to call from unit tests without GPUI globals).
pub(super) fn derive_showcase_palette(
    profile_theme: Option<ProfileTheme>,
    app_theme: Theme,
) -> ShowcasePalette {
    if let Some(pt) = profile_theme {
        let is_light = pt.light();
        let (grad_top, grad_bottom) = pt.card_gradient_stops();
        let text_default = pt.token("--text-default");
        let text_strong = if is_light {
            rgba(0x111214FF)
        } else {
            rgba(0xFFFFFFF7)
        };
        let text_subtle = pt.token("--text-subtle");
        let text_muted = pt.token("--text-muted");
        let (panel_bg, panel_hover, panel_border, divider, pill_bg, pill_border, info_wash) =
            if is_light {
                (
                    rgba(0xFFFFFF7A),
                    rgba(0xFFFFFF9E),
                    rgba(0x00000018),
                    rgba(0x00000016),
                    rgba(0xFFFFFF66),
                    rgba(0x00000016),
                    rgba(0xFFFFFF26),
                )
            } else {
                (
                    rgba(0x00000047),
                    rgba(0x00000062),
                    rgba(0xFFFFFF18),
                    rgba(0xFFFFFF16),
                    rgba(0x00000038),
                    rgba(0xFFFFFF16),
                    rgba(0x00000024),
                )
            };
        let btn_border = if is_light {
            rgba(0x0000001C)
        } else {
            rgba(0xFFFFFF1C)
        };
        let link_color = if is_light {
            mix_rgba(pt.button, rgb(0x000000), 0.15)
        } else {
            mix_rgba(pt.primary, rgb(0xFFFFFF), 0.62)
        };
        let (red_bg, red_hover, red_fg, red_border) = if is_light {
            (
                rgba(0xDA3E4424),
                rgba(0xDA3E4438),
                rgb(0xA61D24),
                rgba(0xDA3E4458),
            )
        } else {
            (
                rgba(0xDA3E4438),
                rgba(0xDA3E4452),
                rgb(0xFFB4B8),
                rgba(0xDA3E4466),
            )
        };
        let (green_bg, green_hover, green_fg, green_border) = if is_light {
            (
                rgba(0x23A55A24),
                rgba(0x23A55A38),
                rgb(0x136D39),
                rgba(0x23A55A58),
            )
        } else {
            (
                rgba(0x23A55A36),
                rgba(0x23A55A50),
                rgb(0x8BEAB0),
                rgba(0x23A55A66),
            )
        };
        return ShowcasePalette {
            themed: true,
            is_light,
            rim_top: pt.primary,
            rim_bottom: pt.secondary,
            grad_top,
            grad_bottom,
            info_wash,
            avatar_cutout: grad_top,
            panel_bg,
            panel_hover,
            panel_border,
            divider,
            pill_bg,
            pill_border,
            text_strong,
            text_default,
            text_subtle,
            text_muted,
            cta_bg: pt.token("--control-primary-background-default"),
            cta_hover: pt.token("--control-primary-background-hover"),
            cta_active: pt.token("--control-primary-background-active"),
            cta_fg: pt.token("--control-primary-text-default"),
            cta_border: pt.token("--user-profile-border"),
            btn_bg: pt.token("--control-secondary-background-default"),
            btn_hover: pt.token("--control-secondary-background-hover"),
            btn_active: pt.token("--control-secondary-background-active"),
            btn_fg: text_default,
            btn_border,
            link_color,
            red_bg,
            red_hover,
            red_fg,
            red_border,
            green_bg,
            green_hover,
            green_fg,
            green_border,
        };
    }

    let is_light = app_theme == Theme::Light;
    if is_light {
        let grad_top = rgba(app_theme.color("--background-surface-high"));
        let grad_bottom = mix_rgba(grad_top, rgb(0xE8EAF0), 0.35);
        let text_strong = rgba(app_theme.color("--text-strong"));
        let text_default = rgba(app_theme.color("--text-default"));
        let text_subtle = rgba(app_theme.color("--text-subtle"));
        let text_muted = rgba(app_theme.color("--text-muted"));
        ShowcasePalette {
            themed: false,
            is_light: true,
            rim_top: rgba(0x0000001A),
            rim_bottom: rgba(0x00000014),
            grad_top,
            grad_bottom,
            info_wash: rgba(0x00000006),
            avatar_cutout: grad_top,
            panel_bg: rgba(0x0000000A),
            panel_hover: rgba(0x00000014),
            panel_border: rgba(0x00000018),
            divider: rgba(0x00000012),
            pill_bg: rgba(0x0000000D),
            pill_border: rgba(0x00000016),
            text_strong,
            text_default,
            text_subtle,
            text_muted,
            cta_bg: rgb(0x5865F2),
            cta_hover: rgb(0x4752C4),
            cta_active: rgb(0x3C45A5),
            cta_fg: rgb(0xFFFFFF),
            cta_border: rgba(0x00000014),
            btn_bg: rgba(0x0000000E),
            btn_hover: rgba(0x0000001A),
            btn_active: rgba(0x00000014),
            btn_fg: text_strong,
            btn_border: rgba(0x00000018),
            link_color: rgb(0x4752C4),
            red_bg: rgba(0xDA3E4420),
            red_hover: rgba(0xDA3E4434),
            red_fg: rgb(0xA61D24),
            red_border: rgba(0xDA3E4450),
            green_bg: rgba(0x23A55A20),
            green_hover: rgba(0x23A55A34),
            green_fg: rgb(0x136D39),
            green_border: rgba(0x23A55A50),
        }
    } else {
        let grad_top = rgb(0x1C1F27);
        let grad_bottom = rgb(0x151820);
        let text_strong = rgba(app_theme.color("--text-strong"));
        let text_default = rgba(app_theme.color("--text-default"));
        let text_subtle = rgba(app_theme.color("--text-subtle"));
        let text_muted = rgba(app_theme.color("--text-muted"));
        ShowcasePalette {
            themed: false,
            is_light: false,
            rim_top: rgba(0xFFFFFF24),
            rim_bottom: rgba(0xFFFFFF12),
            grad_top,
            grad_bottom,
            info_wash: rgba(0x00000018),
            avatar_cutout: grad_top,
            panel_bg: rgba(0x00000038),
            panel_hover: rgba(0xFFFFFF14),
            panel_border: rgba(0xFFFFFF16),
            divider: rgba(0xFFFFFF12),
            pill_bg: rgba(0xFFFFFF0F),
            pill_border: rgba(0xFFFFFF16),
            text_strong,
            text_default,
            text_subtle,
            text_muted,
            cta_bg: rgb(0x5865F2),
            cta_hover: rgb(0x4752C4),
            cta_active: rgb(0x3C45A5),
            cta_fg: rgb(0xFFFFFF),
            cta_border: rgba(0xFFFFFF22),
            btn_bg: rgba(0xFFFFFF12),
            btn_hover: rgba(0xFFFFFF22),
            btn_active: rgba(0xFFFFFF18),
            btn_fg: text_strong,
            btn_border: rgba(0xFFFFFF18),
            link_color: rgb(0x949CF7),
            red_bg: rgba(0xDA3E442E),
            red_hover: rgba(0xDA3E4448),
            red_fg: rgb(0xFFA8AD),
            red_border: rgba(0xDA3E445A),
            green_bg: rgba(0x23A55A2E),
            green_hover: rgba(0x23A55A48),
            green_fg: rgb(0x8BEAB0),
            green_border: rgba(0x23A55A5A),
        }
    }
}

/// Returns concise localized labels for active cosmetic layers (shown ONLY inside a tooltip).
pub(super) fn cosmetics_active_items(cosmetics: &CosmeticsSummary) -> Vec<&'static str> {
    let mut items = Vec::new();
    if cosmetics.theme_colors.is_some() {
        items.push(dc_intl::tr("Theme"));
    }
    if cosmetics.has_banner {
        items.push(dc_intl::tr("Banner"));
    }
    if cosmetics.has_nameplate {
        items.push(dc_intl::tr("Nameplate"));
    }
    if cosmetics.has_name_style {
        items.push(dc_intl::tr("Display Name Styles"));
    }
    if cosmetics.has_frame {
        items.push(dc_intl::tr("Profile Frame"));
    }
    if cosmetics.has_effect {
        items.push(dc_intl::tr("Profile Effect"));
    }
    items
}

/// Cycles `current` inside `ids` by `delta` with Euclidean wrap-around.
/// Returns `None` when cycling cannot change the selection (`len <= 1` or `current` absent).
pub(super) fn cycle_target(ids: &[Id], current: Id, delta: isize) -> Option<Id> {
    if ids.len() <= 1 {
        return None;
    }
    let idx = ids.iter().position(|&id| id == current)?;
    let len = ids.len() as isize;
    let next = (idx as isize + delta).rem_euclid(len) as usize;
    let target = ids[next];
    (target != current).then_some(target)
}

/// Converts a linear mixer gain factor (`1.0` = unity) to an integer perceptual slider percent
/// clamped to `0..=max_pct` (supports VolumeBooster caps above `200%`).
pub(super) fn volume_factor_to_percent(factor: f32, max_pct: u32) -> u32 {
    let top = max_pct.max(100);
    menu_slider::amplitude_to_perceptual(factor, top)
}

/// Converts an integer perceptual slider percent (`0..=max_pct`) back to a linear mixer factor.
pub(super) fn volume_percent_to_factor(percent: u32, max_pct: u32) -> f32 {
    let top = max_pct.max(100);
    menu_slider::perceptual_to_amplitude(percent.min(top), top)
}

fn normalize_presence_status(raw: &str) -> &str {
    match raw {
        "online" | "idle" | "dnd" | "offline" | "invisible" => raw,
        _ => "offline",
    }
}

fn presence_label(raw: &str) -> &'static str {
    match raw {
        "online" => dc_intl::tr("Online"),
        "idle" => dc_intl::tr("Idle"),
        "dnd" => dc_intl::tr("Do Not Disturb"),
        _ => dc_intl::tr("Offline"),
    }
}

fn activity_verb(kind: ActivityKind) -> &'static str {
    match kind {
        ActivityKind::Playing => dc_intl::tr("Playing"),
        ActivityKind::Listening => dc_intl::tr("Listening to"),
        ActivityKind::Streaming => dc_intl::tr("Streaming"),
        ActivityKind::Watching => dc_intl::tr("Watching"),
        ActivityKind::Competing => dc_intl::tr("Competing in"),
        ActivityKind::Custom => dc_intl::tr("Activity"),
    }
}

fn activity_elapsed_label(started_ms: Option<u64>) -> Option<String> {
    let start = started_ms?;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis() as u64;
    let secs = now_ms.saturating_sub(start) / 1000;
    let duration = contract::format_elapsed(secs);
    Some(dc_intl::format("M9Fexd", &[("duration", duration.into())]))
}

fn truncate_chars(text: &str, max_chars: usize) -> (String, bool) {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        (format!("{}…", head.trim_end()), true)
    } else {
        (text.to_owned(), false)
    }
}

fn action_pill(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    glyph: &'static str,
    bg: Rgba,
    hover_bg: Rgba,
    text_color: Rgba,
    border: Rgba,
    height: f32,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .h(px(height))
        .px(px(12.))
        .min_w(px(0.))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(8.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(px(13.))
        .font_weight(FontWeight(600.))
        .text_color(text_color)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .child(
            gpui::svg()
                .path(format!("icons/{glyph}.svg"))
                .size(px(15.))
                .flex_none()
                .text_color(text_color),
        )
        .child(div().min_w(px(0.)).truncate().child(label.into()))
}

fn small_step_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    active: bool,
    sp: &ShowcasePalette,
) -> gpui::Stateful<gpui::Div> {
    let bg = if active { sp.cta_bg } else { sp.btn_bg };
    let hover = if active { sp.cta_hover } else { sp.btn_hover };
    let border = if active { sp.cta_border } else { sp.btn_border };
    let fg = if active { sp.cta_fg } else { sp.btn_fg };
    div()
        .id(id.into())
        .h(px(26.))
        .px(px(8.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(px(11.))
        .font_weight(FontWeight(600.))
        .text_color(fg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(label.into())
}

fn status_chip(
    label: String,
    glyph: &'static str,
    tint: Rgba,
    bg: Rgba,
    border: Rgba,
) -> AnyElement {
    div()
        .h(px(24.))
        .px(px(8.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(px(11.))
        .font_weight(FontWeight(600.))
        .text_color(tint)
        .child(
            gpui::svg()
                .path(format!("icons/{glyph}.svg"))
                .size(px(12.))
                .flex_none()
                .text_color(tint),
        )
        .child(label)
        .into_any_element()
}

fn section_heading(text: &'static str, fg: Rgba) -> AnyElement {
    div()
        .text_size(px(11.))
        .font_weight(FontWeight(700.))
        .text_color(fg)
        .child(text.to_uppercase())
        .into_any_element()
}

fn role_pill(role: &RoleChip, sp: &ShowcasePalette, gradient: Option<RoleColors>) -> AnyElement {
    let dot_el = match gradient {
        Some(colors) => div()
            .flex_none()
            .size(px(10.))
            .child(img(crate::ui::role_gradient::circle(&colors, 10, 1.)).size(px(10.)))
            .into_any_element(),
        None => {
            let dot = role.color.filter(|&c| c != 0).map(rgb).unwrap_or_else(|| {
                if sp.is_light {
                    rgb(0x6D727A)
                } else {
                    rgb(0x949BA4)
                }
            });
            div()
                .flex_none()
                .size(px(10.))
                .rounded_full()
                .bg(dot)
                .into_any_element()
        }
    };
    div()
        .h(px(23.))
        .px(px(7.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .rounded(px(6.))
        .border_1()
        .border_color(sp.pill_border)
        .bg(sp.pill_bg)
        .text_size(px(12.))
        .font_weight(FontWeight(500.))
        .text_color(sp.text_default)
        .child(dot_el)
        .child(div().max_w(px(150.)).truncate().child(role.name.clone()))
        .into_any_element()
}

impl Root {
    /// Cycles the focused guild voice participant left/right (for Left/Right arrow keys).
    /// Returns `true` when focus moved to another participant.
    pub(in crate::ui) fn cycle_focused_participant(
        &mut self,
        delta: isize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.voice_view_open() || self.call_popped_out() || self.vv.fullscreen {
            return false;
        }
        let Some((current_user, _)) = self.vv.focus.tile else {
            return false;
        };
        let (guild, channel) = self.vv.shown_call;
        if guild == 0 || channel == 0 {
            return false;
        }
        let mut ids: Vec<Id> = self
            .stores
            .voice_members(guild, channel)
            .into_iter()
            .map(|state| state.user_id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let Some(next) = cycle_target(&ids, current_user, delta) else {
            return false;
        };
        self.vv.focus.tile = Some((next, TileKind::User));
        self.vv.switcher.chooser_open = false;
        self.voice_view_moved(cx);
        cx.notify();
        true
    }

    /// Click-through animated Profile Effect overlay over the Showcase identity card.
    /// Never attaches pointer handlers so clicks pass strictly through to the card below.
    pub(super) fn render_showcase_effect_overlay(
        &self,
        user: Id,
        guild: Option<Id>,
        card_width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let sku = self.profile_effect_sku_in(user, guild)?;
        let key = format!("voice-showcase-effect-{user}");
        let hovering = self.profile_effect_hovered(&key);
        self.profile_effect_layer(
            &key,
            sku,
            EffectSurface::profile(card_width, hovering),
            window,
            cx,
        )
    }

    /// Focused call header: translucent back-to-grid pill (`←` + `Grid View` + `Esc` keycap hint),
    /// crisp `Guild › Channel › User` breadcrumb, and members count toggle compatible with `focused.rs`.
    pub(super) fn render_focused_header(
        &self,
        width: f32,
        count: usize,
        compact: bool,
        show_members_toggle: bool,
        channel_name: String,
        user_title: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let guild = self
            .stores
            .guild(self.vv.shown_call.0)
            .map(|g| g.name.as_str())
            .unwrap_or_default();
        let grid = dc_intl::tr("Grid View");
        let back = div()
            .id("call-back")
            .parity("call-back")
            .aria_label(grid)
            .flex_none()
            .h(px(32.))
            .px(px(10.))
            .flex()
            .gap(px(7.))
            .items_center()
            .rounded(px(8.))
            .border_1()
            .border_color(rgba(0xFFFFFF24))
            .bg(rgba(0xFFFFFF14))
            .text_color(rgb(0xFFFFFF))
            .cursor_pointer()
            .hover(|s| s.bg(rgba(0xFFFFFF22)).border_color(rgba(0xFFFFFF38)))
            .active(|s| s.bg(rgba(0xFFFFFF0E)))
            .child(mid_icon("arrow_large_left", 15., "--white"))
            .when(width >= 300., |d| {
                d.child(
                    div()
                        .max_w(px((width - 228.).clamp(62., 190.)))
                        .truncate()
                        .child(grid),
                )
            })
            .child(
                div()
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(rgba(0xFFFFFF22))
                    .bg(rgba(0x00000040))
                    .text_size(px(10.))
                    .font_weight(FontWeight(600.))
                    .text_color(rgb(0xD0D2DD))
                    .child("Esc"),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.back_to_grid(window, cx);
            }));

        let breadcrumb = if width >= 650. {
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap(px(8.))
                .overflow_hidden()
                .when(!guild.is_empty(), |d| {
                    d.child(
                        div()
                            .max_w(px(180.))
                            .truncate()
                            .text_color(color("--text-muted"))
                            .child(guild.to_owned()),
                    )
                    .child(div().text_color(color("--text-muted")).child("›"))
                })
                .child(
                    div()
                        .max_w(px(180.))
                        .truncate()
                        .text_color(color("--text-muted"))
                        .child(channel_name),
                )
                .child(div().text_color(color("--text-muted")).child("›"))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .font_weight(FontWeight(600.))
                        .text_color(color("--text-strong"))
                        .child(user_title),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .font_weight(FontWeight(600.))
                .text_color(color("--text-strong"))
                .child(user_title)
                .into_any_element()
        };

        let hidden = if compact {
            !self.vv.switcher.chooser_open
        } else {
            self.vv.members_hidden
        };
        let label = dc_intl::tr(if hidden {
            "Show Members"
        } else {
            "Hide Members"
        });
        let toggle = div()
            .id("focus-members")
            .aria_label(format!("{label} ({count})"))
            .parity("call-chooser")
            .flex_none()
            .flex()
            .gap(px(5.))
            .items_center()
            .h(px(32.))
            .px(px(9.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgba(0xFFFFFF1A))
            .bg(rgba(0xFFFFFF10))
            .cursor_pointer()
            .hover(|s| s.bg(rgba(0xFFFFFF1E)).border_color(rgba(0xFFFFFF2E)))
            .child(icon("members", 17., "--interactive-icon-default"))
            .child(count.to_string())
            .child(icon(
                if hidden {
                    "clips_chevron_down"
                } else {
                    "clips_chevron_up"
                },
                14.,
                "--interactive-icon-default",
            ))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                if compact {
                    this.vv.switcher.chooser_open = hidden;
                    if hidden {
                        this.vv.menu = None;
                    }
                } else {
                    this.vv.members_hidden = !this.vv.members_hidden;
                }
                cx.notify();
            }));
        let toggle = self.header_stop(toggle, "focus-members", cx);

        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap(px(if width < 350. { 6. } else { 12. }))
            .mr(px(8.))
            .text_size(px(14.))
            .font_weight(FontWeight(500.))
            .text_color(color("--text-strong"))
            .child(self.header_stop(back, "focus-back", cx))
            .child(breadcrumb)
            .when(show_members_toggle, |row| {
                row.child(self.with_tip(
                    "focus-members-tip",
                    Tip::text(label, Side::Bottom),
                    toggle,
                    cx,
                ))
            })
            .into_any_element()
    }

    /// Renders the centered Focused Participant Showcase card with full Discord Profile Theme
    /// parity, real badge icons, thought-bubble custom status, click-through Profile Frames
    /// (scoped to the portrait identity column in 2-col mode), and animated Profile Effects.
    pub(super) fn render_participant_showcase(
        &mut self,
        person: &Participant,
        data: &FocusedParticipantData,
        width: f32,
        height: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let layout = compute_showcase_layout(width, height);
        let uid = data.user_id;
        let guild = data.guild_id;
        let bio_expanded = self.vv.showcase_state.bio_expanded_for == Some(uid);

        // Lazy profile metadata/frame request (deduplicated, zero new HTTP endpoints).
        self.want_call_banner_profile(uid, guild);
        self.request_profile_frame(uid);

        // Seed LocalCosmetics catalog effect into the store when active so it plays immediately.
        if crate::plugin_on!("LocalCosmetics")
            && let Some(sku) = self.profile_effect_sku_in(uid, guild)
            && self.profile_effects.borrow().store.get(sku).is_none()
            && let Some(fx) = self
                .local
                .catalog
                .effects
                .get(&sku)
                .filter(|fx| !fx.layers.is_empty())
        {
            self.profile_effects
                .borrow_mut()
                .store
                .insert_for(sku, fx.clone());
        }

        let palette = self.profile_palette(uid, guild, false);
        let sp = derive_showcase_palette(palette.theme, crate::ui::theme());

        // Compute bounded safe-zone for any active Profile Frame (scoped to hero column in 2-col mode,
        // matching Discord's UserProfileModalV2 so frames NEVER cover the right column's pills).
        let window_height = f32::from(window.viewport_size().height);
        let frame_w = if layout.two_column {
            layout.hero_width
        } else {
            layout.card_width
        };
        let active_frame = self.profile_frame_in(uid, guild);
        let safe = compute_frame_safe_margins(
            active_frame.as_ref(),
            frame_w,
            (width - layout.pad_x * 2.).max(1.),
            (height - layout.pad_y * 2.).max(1.),
        );
        let card_h = if layout.two_column {
            (height - layout.pad_y * 2. - safe.top - safe.bottom)
                .clamp(280., 580.)
                .min((height - 16.).max(1.))
        } else {
            (height - layout.pad_y * 2. - safe.top - safe.bottom)
                .max(1.)
                .min(680.)
        };
        let card_w = (layout.card_width - safe.side * 2.).max(layout.hero_width.min(width - 24.));
        let eff_layout = ShowcaseLayout {
            card_width: card_w,
            card_height: card_h,
            hero_width: if layout.two_column {
                layout.hero_width.min(card_w)
            } else {
                card_w
            },
            info_width: if layout.two_column {
                (card_w - layout.hero_width.min(card_w)).max(1.)
            } else {
                card_w
            },
            ..layout
        };

        let (frame_back, frame_front) = self.profile_frame_layers_in(
            uid,
            guild,
            eff_layout.hero_width,
            Some(eff_layout.card_height),
            FrameSurface::Popout,
            window_height,
        );
        let framed = !frame_back.is_empty() || !frame_front.is_empty();

        // Click-through animated Profile Effect inside the hero column.
        let effect_layer =
            self.render_showcase_effect_overlay(uid, guild, eff_layout.hero_width, window, cx);
        let effect_key = format!("voice-showcase-effect-{uid}");

        let hero = self.showcase_hero_panel(
            person,
            data,
            &palette,
            &sp,
            eff_layout,
            safe.inner_bottom_pad,
            effect_layer,
            effect_key,
            window,
            cx,
        );
        let info = self.showcase_info_panel(
            data,
            &sp,
            eff_layout,
            bio_expanded,
            safe.inner_bottom_pad,
            cx,
        );

        let card_bg = linear_gradient(
            180.,
            linear_color_stop(sp.grad_top, 0.),
            linear_color_stop(sp.grad_bottom, 1.),
        );
        let rim_bg = linear_gradient(
            180.,
            linear_color_stop(sp.rim_top, 0.),
            linear_color_stop(sp.rim_bottom, 1.),
        );
        let shadow = vec![gpui::BoxShadow {
            color: hsla(0., 0., 0., if sp.is_light { 0.18 } else { 0.45 }),
            offset: point(px(0.), px(18.)),
            blur_radius: px(42.),
            spread_radius: px(0.),
            inset: false,
        }];

        let card_shell = if eff_layout.two_column {
            // Left identity column hosts the Profile Frame outside `overflow_hidden()` so top crests
            // rise cleanly without touching the right info column (exact Discord modal parity).
            let hero_host = div()
                .relative()
                .flex_none()
                .w(px(eff_layout.hero_width))
                .h_full()
                .children(frame_back)
                .child(
                    div()
                        .relative()
                        .size_full()
                        .rounded_l(px(15.))
                        .overflow_hidden()
                        .child(hero),
                )
                .children(frame_front);

            let inner = div()
                .relative()
                .size_full()
                .rounded(px(15.))
                .bg(card_bg)
                .flex()
                .flex_row()
                .child(hero_host)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .h_full()
                        .rounded_r(px(15.))
                        .overflow_hidden()
                        .child(info),
                );

            div()
                .relative()
                .flex_none()
                .w(px(eff_layout.card_width))
                .h(px(eff_layout.card_height))
                .p(px(if sp.themed { 2. } else { 1. }))
                .rounded(px(17.))
                .bg(rim_bg)
                .shadow(shadow)
                .child(inner)
        } else {
            let inner = div()
                .id("voice-showcase-scroll")
                .relative()
                .size_full()
                .rounded(px(15.))
                .bg(card_bg)
                .overflow_y_scroll()
                .track_scroll(&self.vv.showcase_state.scroll)
                .flex()
                .flex_col()
                .child(hero)
                .child(info);

            let outer = div()
                .relative()
                .flex_none()
                .w(px(eff_layout.card_width))
                .h(px(eff_layout.card_height))
                .p(px(if sp.themed { 2. } else { 1. }))
                .rounded(px(17.))
                .bg(rim_bg)
                .shadow(shadow)
                .when(!framed, |d| d.overflow_hidden())
                .children(frame_back)
                .child(inner)
                .children(frame_front);
            outer
        };

        // Transparent wrapper over the seamless full-bleed ambient canvas owned by `focused.rs`.
        // Subtle radial-feeling glow band behind the card highlights the user's Profile Theme.
        let glow_top = Rgba {
            a: if sp.themed { 0.16 } else { 0.08 },
            ..data.ambient.accent
        };
        div()
            .relative()
            .size_full()
            .px(px(eff_layout.pad_x + safe.side))
            .pt(px(eff_layout.pad_y + safe.top))
            .pb(px(eff_layout.pad_y + safe.bottom))
            .flex()
            .items_center()
            .justify_center()
            .child(div().absolute().inset_0().bg(linear_gradient(
                180.,
                linear_color_stop(glow_top, 0.),
                linear_color_stop(rgba(0x00000000), 0.72),
            )))
            .child(card_shell)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn showcase_hero_panel(
        &self,
        person: &Participant,
        data: &FocusedParticipantData,
        palette: &crate::ui::dm_profile::Palette,
        sp: &ShowcasePalette,
        layout: ShowcaseLayout,
        inner_bottom_pad: f32,
        effect_layer: Option<AnyElement>,
        effect_key: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let uid = data.user_id;
        let guild = data.guild_id;
        let avatar_px = layout.avatar_px;
        let avatar_size = layout.avatar_size();
        let cutout_pad = if avatar_px >= 120. { 8. } else { 6. };
        let ring_spread = if avatar_px >= 120. { 4. } else { 3.5 };
        let focused_window = crate::ui::motion::window_active();
        let plays = crate::ui::avatar_play::user_tile_plays(
            data.audio.speaking,
            focused_window,
            false,
            crate::ui::motion::reduced(),
            self.pref_on("animate_gifs", true),
        );
        let side = crate::ui::cdn::side_for(avatar_px, self.ui_scale.get());
        let (still_key, _) = self.guild_avatar_source_at(&person.user, guild, side);
        let (row_key, _) = self.guild_avatar_source_in(&person.user, guild);
        let loading = self.images.get(&still_key).is_none() && self.images.get(&row_key).is_none();

        let banner_layer = self.call_tile_banner_layer(
            uid,
            guild,
            SHOWCASE_SCOPE,
            layout.hero_width,
            layout.banner_height,
            0.,
            cx,
        );
        let banner_fallback = if sp.themed {
            linear_gradient(
                135.,
                linear_color_stop(sp.rim_top, 0.),
                linear_color_stop(sp.rim_bottom, 1.),
            )
            .into()
        } else {
            self.tile_theme_gradient(&person.user)
                .unwrap_or_else(|| self.profile_banner_fill(&person.user, guild).into())
        };
        let scrim_end = Rgba {
            a: 0.78,
            ..sp.grad_top
        };
        let banner_box = div()
            .relative()
            .w_full()
            .h(px(layout.banner_height))
            .overflow_hidden()
            .bg(banner_fallback)
            .children(banner_layer)
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(gpui::relative(0.48))
                    .bg(linear_gradient(
                        180.,
                        linear_color_stop(rgba(0x00000000), 0.),
                        linear_color_stop(scrim_end, 1.),
                    )),
            );

        let ring_color = if data.audio.playing_soundboard {
            Some(mid("--brand-500"))
        } else if data.audio.speaking {
            Some(mid("--status-speaking"))
        } else {
            None
        };
        let norm_status = normalize_presence_status(data.presence_status.as_str());
        let avatar_el = self.call_tile_avatar(
            &person.user,
            AvatarOptions {
                guild,
                status: norm_status,
                size: avatar_size,
                probe: false,
                hovered: false,
                only_animate_decoration_on_hover:
                    crate::ui::avatar_play::user_tile_decoration_on_hover(
                        data.audio.speaking,
                        focused_window,
                        false,
                    ),
                typing: false,
                avatar_override: None,
                decoration_override: None,
                speaking_ring: None,
                tile_scope: SHOWCASE_SCOPE,
            },
            plays,
            cx,
        );

        let avatar_left = 18.;
        let avatar_top = layout.banner_height - avatar_px * 0.50;
        let header_h = avatar_top + avatar_px + 8.;

        // Card-matched circular cutout ring behind avatar so it never shows a gray circle on themed cards.
        let avatar_cluster = div()
            .id(SharedString::from(format!("showcase-avatar-{uid}")))
            .relative()
            .size(px(avatar_px + cutout_pad * 2.))
            .rounded_full()
            .bg(sp.avatar_cutout)
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when_some(ring_color, |this, ring| {
                this.child(
                    div()
                        .absolute()
                        .inset(px(-ring_spread))
                        .rounded_full()
                        .border(px(ring_spread))
                        .border_color(ring),
                )
            })
            .when(loading, |this| {
                this.child(
                    div()
                        .absolute()
                        .inset(px(cutout_pad))
                        .rounded_full()
                        .bg(sp.panel_bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon("sb_discord", avatar_px * 0.48, "--text-muted")),
                )
            })
            .child(avatar_el)
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.open_full_profile_modal(uid, cx);
            }));
        let avatar_with_tip = self.with_tip(
            format!("showcase-avatar-tip-{uid}"),
            Tip::text(presence_label(norm_status), Side::Top),
            avatar_cluster,
            cx,
        );

        // Authentic Discord thought-bubble custom status beside the avatar (never a flat box).
        let bubble_left = avatar_left + avatar_px + cutout_pad + 10.;
        let bubble_max_w = (layout.hero_width - bubble_left - 16.).clamp(110., 181.);
        let status_bubble = self.status_bubble_at_with(
            uid,
            guild,
            palette,
            StatusBubbleOptions {
                parity: "voice-showcase-status",
                probe_id: None,
                left: bubble_left,
                top: (layout.banner_height - 8.).max(8.),
                max_width: bubble_max_w,
                prompt: None,
                click_to_edit: data.is_me,
                select: None,
            },
            window,
            cx,
        );

        let header = div()
            .relative()
            .flex_none()
            .w_full()
            .h(px(header_h))
            .child(banner_box)
            .child(
                div()
                    .absolute()
                    .left(px(avatar_left - cutout_pad))
                    .top(px(avatar_top - cutout_pad))
                    .child(avatar_with_tip),
            )
            .children(status_bubble);

        if let Some(url) = person.user.tag.as_ref().and_then(|t| t.badge_url())
            && !self.images.contains_key(&url)
        {
            self.want_image(url.clone(), url, cx);
        }

        let styled_display_name = crate::ui::name_styles::name(
            format!("voice-showcase-name-{uid}"),
            data.display_name.clone(),
            self.name_styles(&person.user, guild).as_ref(),
            crate::ui::name_styles::Display::Animated,
        );

        // Real Discord icon-based badge pill with tooltips and `+N` overflow.
        let badge_pill = self.badge_pill_in("voice-showcase", uid, guild, palette, cx);

        let stream_cta = (data.stream.active && !data.stream.ended)
            .then(|| self.showcase_stream_cta(data, sp, cx));

        let hover_key = effect_key;
        div()
            .id(SharedString::from(format!("voice-showcase-hero-{uid}")))
            .relative()
            .flex_none()
            .w(px(layout.hero_width))
            .map(|d| {
                if layout.two_column {
                    d.h_full().border_r_1().border_color(sp.divider)
                } else {
                    d.border_b_1().border_color(sp.divider)
                }
            })
            .flex()
            .flex_col()
            .on_hover(cx.listener(move |this, inside: &bool, _, cx| {
                this.profile_effect_hover(&hover_key, *inside, cx);
            }))
            .child(header)
            .child(
                div()
                    .px(px(18.))
                    .pt(px(2.))
                    .pb(px(16. + inner_bottom_pad))
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .text_size(px(22.))
                                    .line_height(px(28.))
                                    .font_weight(FontWeight(700.))
                                    .text_color(sp.text_strong)
                                    .child(styled_display_name),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_x(px(6.))
                                    .gap_y(px(4.))
                                    .text_size(px(13.))
                                    .text_color(sp.text_muted)
                                    .child(format!("@{}", data.username))
                                    .when_some(data.pronouns.clone(), |d, pronouns| {
                                        d.child(
                                            div()
                                                .flex_none()
                                                .size(px(3.))
                                                .rounded_full()
                                                .bg(sp.text_muted),
                                        )
                                        .child(pronouns)
                                    })
                                    .when_some(person.user.tag.as_ref(), |d, tag| {
                                        d.child(self.profile_server_tag_button(
                                            tag,
                                            palette,
                                            format!("voice-showcase-tag-{uid}"),
                                            cx,
                                        ))
                                    })
                                    .children(badge_pill),
                            ),
                    )
                    .when(layout.two_column, |d| d.child(div().flex_1().min_h(px(0.))))
                    .children(stream_cta.or_else(|| {
                        data.joined_at_label.clone().map(|joined| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_size(px(12.))
                                .text_color(sp.text_muted)
                                .child(
                                    gpui::svg()
                                        .path("icons/events.svg")
                                        .size(px(14.))
                                        .flex_none()
                                        .text_color(sp.text_muted),
                                )
                                .child(dc_intl::tr("Member Since"))
                                .child("·")
                                .child(joined)
                                .into_any_element()
                        })
                    })),
            )
            .children(effect_layer)
            .into_any_element()
    }

    fn showcase_stream_cta(
        &self,
        data: &FocusedParticipantData,
        sp: &ShowcasePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let uid = data.user_id;
        let watching = data.stream.watching;
        let is_me = data.is_me;
        let buttons = if is_me {
            div()
                .flex()
                .gap(px(8.))
                .child(
                    action_pill(
                        format!("showcase-focus-stream-{uid}"),
                        dc_intl::tr("View Stream"),
                        "voice_view_stream",
                        rgb(0xDA3E44),
                        rgb(0xE85358),
                        rgb(0xFFFFFF),
                        rgba(0xFFFFFF22),
                        34.,
                    )
                    .flex_1()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.focus_stream_tile(uid, cx);
                    })),
                )
                .child(
                    action_pill(
                        format!("showcase-change-stream-{uid}"),
                        dc_intl::tr("Change Stream"),
                        "menu_change_stream",
                        sp.btn_bg,
                        sp.btn_hover,
                        sp.btn_fg,
                        sp.btn_border,
                        34.,
                    )
                    .flex_1()
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_go_live(cx);
                    })),
                )
        } else if watching {
            div()
                .flex()
                .gap(px(8.))
                .child(
                    action_pill(
                        format!("showcase-focus-stream-{uid}"),
                        dc_intl::tr("View Stream"),
                        "clips_eye",
                        sp.cta_bg,
                        sp.cta_hover,
                        sp.cta_fg,
                        sp.cta_border,
                        34.,
                    )
                    .flex_1()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.focus_stream_tile(uid, cx);
                    })),
                )
                .child(
                    action_pill(
                        format!("showcase-stop-watch-{uid}"),
                        dc_intl::tr("Stop Watching"),
                        "menu_stop_stream",
                        sp.red_bg,
                        sp.red_hover,
                        sp.red_fg,
                        sp.red_border,
                        34.,
                    )
                    .flex_1()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.unwatch_stream_of(uid, cx);
                    })),
                )
        } else {
            let (guild, channel) = (data.guild_id.unwrap_or(0), data.channel_id);
            div().flex().child(
                action_pill(
                    format!("showcase-watch-stream-{uid}"),
                    dc_intl::tr("Watch Stream"),
                    "clips_play",
                    rgb(0xDA3E44),
                    rgb(0xE85358),
                    rgb(0xFFFFFF),
                    rgba(0xFFFFFF22),
                    34.,
                )
                .flex_1()
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.watch_stream_joining_with(guild, channel, uid, false, cx);
                })),
            )
        };

        div()
            .p(px(12.))
            .rounded(px(12.))
            .border_1()
            .border_color(rgba(0xDA3E4466))
            .bg(sp.panel_bg)
            .flex()
            .flex_col()
            .gap(px(9.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .h(px(20.))
                            .px(px(7.))
                            .flex()
                            .flex_none()
                            .items_center()
                            .rounded(px(5.))
                            .bg(rgb(0xDA3E44))
                            .text_size(px(10.))
                            .font_weight(FontWeight(700.))
                            .text_color(rgb(0xFFFFFF))
                            .child(dc_intl::t("dI3q4h").to_uppercase()),
                    )
                    .when_some(
                        data.stream.quality_label.clone().filter(|s| !s.is_empty()),
                        |d, q| {
                            d.child(
                                div()
                                    .h(px(20.))
                                    .px(px(6.))
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(sp.pill_border)
                                    .bg(sp.pill_bg)
                                    .text_size(px(10.))
                                    .font_weight(FontWeight(600.))
                                    .text_color(sp.text_default)
                                    .child(q),
                            )
                        },
                    )
                    .when_some(
                        data.stream.app_name.clone().filter(|s| !s.is_empty()),
                        |d, app| {
                            d.child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight(600.))
                                    .text_color(sp.text_default)
                                    .child(app),
                            )
                        },
                    )
                    .when(data.stream.viewer_count > 0, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(sp.text_muted)
                                .child(crate::ui::stream_viewers::spectators(
                                    data.stream.viewer_count,
                                )),
                        )
                    }),
            )
            .child(buttons)
            .into_any_element()
    }

    fn showcase_info_panel(
        &self,
        data: &FocusedParticipantData,
        sp: &ShowcasePalette,
        layout: ShowcaseLayout,
        bio_expanded: bool,
        inner_bottom_pad: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let uid = data.user_id;
        let audio_strip = self.showcase_audio_status_strip(data, sp);
        let bio_section = self.showcase_bio_section(data, sp, bio_expanded, cx);
        let roles_section = self.showcase_roles_section(data, sp);
        let live_stats_section = self.showcase_live_stats_section(data, sp);
        let activity_section = data
            .activity
            .as_ref()
            .map(|act| self.showcase_activity_card(act, sp, cx));
        let controls_section = self.showcase_controls_section(data, sp, cx);

        let middle = div()
            .id(format!("voice-showcase-info-{uid}"))
            .flex()
            .flex_col()
            .gap(px(12.))
            .map(|d| {
                if layout.two_column {
                    d.flex_1()
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .track_scroll(&self.vv.showcase_state.scroll)
                } else {
                    d.w_full()
                }
            })
            .children(bio_section)
            .children(roles_section)
            .child(live_stats_section)
            .children(activity_section);

        div()
            .flex_1()
            .min_w(px(0.))
            .map(|d| {
                if layout.two_column {
                    d.h_full()
                } else {
                    d.w_full()
                }
            })
            .bg(sp.info_wash)
            .p(px(18.))
            .pb(px(18. + inner_bottom_pad))
            .flex()
            .flex_col()
            .justify_between()
            .gap(px(12.))
            .child(audio_strip)
            .child(middle)
            .child(controls_section)
            .into_any_element()
    }

    fn showcase_audio_status_strip(
        &self,
        data: &FocusedParticipantData,
        sp: &ShowcasePalette,
    ) -> AnyElement {
        let audio = &data.audio;
        let mut chips = Vec::new();

        if audio.speaking {
            chips.push(status_chip(
                dc_intl::tr("Speaking").to_owned(),
                "voice_view_channel",
                sp.green_fg,
                sp.green_bg,
                sp.green_border,
            ));
        } else if audio.local_mute {
            chips.push(status_chip(
                dc_intl::tr("Muted").to_owned(),
                "overlay_server_muted",
                sp.red_fg,
                sp.red_bg,
                sp.red_border,
            ));
        } else if audio.muted || audio.self_mute {
            chips.push(status_chip(
                dc_intl::tr("Muted").to_owned(),
                "voice_member_muted",
                sp.red_fg,
                sp.red_bg,
                sp.red_border,
            ));
        } else {
            chips.push(status_chip(
                dc_intl::tr("Unmuted").to_owned(),
                "cp_mic",
                sp.text_default,
                sp.pill_bg,
                sp.pill_border,
            ));
        }

        if audio.deafened || audio.self_deaf {
            chips.push(status_chip(
                dc_intl::tr("Deafened").to_owned(),
                "overlay_headphones_slash",
                sp.red_fg,
                sp.red_bg,
                sp.red_border,
            ));
        }
        if audio.playing_soundboard {
            chips.push(status_chip(
                dc_intl::tr("Soundboard").to_owned(),
                "activity_music",
                sp.link_color,
                sp.pill_bg,
                sp.pill_border,
            ));
        }
        if audio.camera_on {
            chips.push(status_chip(
                dc_intl::tr("Camera").to_owned(),
                "dm_video",
                sp.text_default,
                sp.pill_bg,
                sp.pill_border,
            ));
        }
        if data.stream.active && !data.stream.ended {
            chips.push(status_chip(
                dc_intl::t("dI3q4h").to_uppercase(),
                "voice_view_stream",
                sp.red_fg,
                sp.red_bg,
                sp.red_border,
            ));
        }

        div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .children(chips)
            .into_any_element()
    }

    fn showcase_bio_section(
        &self,
        data: &FocusedParticipantData,
        sp: &ShowcasePalette,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let uid = data.user_id;
        let has_bio = data.bio.as_ref().is_some_and(|b| !b.trim().is_empty());
        if !has_bio && !data.bio_loading {
            return None;
        }
        let body = if let Some(bio) = data.bio.as_ref().filter(|b| !b.trim().is_empty()) {
            let (shown, truncated) = if expanded {
                (bio.to_string(), bio.chars().count() > BIO_COLLAPSE_CHARS)
            } else {
                truncate_chars(bio.as_ref(), BIO_COLLAPSE_CHARS)
            };
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(19.))
                        .text_color(sp.text_default)
                        .child(shown),
                )
                .when(truncated, |d| {
                    d.child(
                        div()
                            .id(format!("showcase-bio-toggle-{uid}"))
                            .self_start()
                            .text_size(px(12.))
                            .font_weight(FontWeight(600.))
                            .text_color(sp.link_color)
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.85))
                            .child(dc_intl::tr(if expanded {
                                "Show Less"
                            } else {
                                "Show More"
                            }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                let current = this.vv.showcase_state.bio_expanded_for;
                                this.vv.showcase_state.bio_expanded_for = if current == Some(uid) {
                                    None
                                } else {
                                    Some(uid)
                                };
                                cx.notify();
                            })),
                    )
                })
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().h(px(12.)).w_full().rounded(px(4.)).bg(sp.pill_bg))
                .child(div().h(px(12.)).w(px(180.)).rounded(px(4.)).bg(sp.pill_bg))
                .into_any_element()
        };

        Some(
            div()
                .p(px(12.))
                .rounded(px(12.))
                .border_1()
                .border_color(sp.panel_border)
                .bg(sp.panel_bg)
                .flex()
                .flex_col()
                .gap(px(7.))
                .child(section_heading(dc_intl::tr("About Me"), sp.text_muted))
                .child(body)
                .into_any_element(),
        )
    }

    fn showcase_roles_section(
        &self,
        data: &FocusedParticipantData,
        sp: &ShowcasePalette,
    ) -> Option<AnyElement> {
        if data.roles.is_empty() {
            return None;
        }
        let guild_store = data.guild_id.and_then(|gid| self.stores.guild(gid));
        let (visible, overflow) = contract::truncate_roles(&data.roles, MAX_VISIBLE_ROLES);
        Some(
            div()
                .p(px(12.))
                .rounded(px(12.))
                .border_1()
                .border_color(sp.panel_border)
                .bg(sp.panel_bg)
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(section_heading(dc_intl::tr("Roles"), sp.text_muted))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(5.))
                        .children(visible.iter().map(|role| {
                            let grad = guild_store.and_then(|g| g.role_colors_of(role.id));
                            role_pill(role, sp, grad)
                        }))
                        .when(overflow > 0, |d| {
                            d.child(
                                div()
                                    .h(px(23.))
                                    .px(px(7.))
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(sp.pill_border)
                                    .bg(sp.pill_bg)
                                    .text_size(px(11.))
                                    .font_weight(FontWeight(600.))
                                    .text_color(sp.text_muted)
                                    .child(format!("+{overflow}")),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    fn showcase_live_stats_section(
        &self,
        data: &FocusedParticipantData,
        sp: &ShowcasePalette,
    ) -> AnyElement {
        use contract::VoiceActivityState;

        let it = dc_intl::locale().starts_with("it");
        let label = |en: &'static str, ita: &'static str| if it { ita } else { en };
        let stats = &data.live_stats;

        let row = |k: &'static str, v: String, accent: Option<Rgba>| -> AnyElement {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(sp.text_muted)
                        .min_w(px(0.))
                        .truncate()
                        .child(k),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .font_weight(FontWeight(600.))
                        .text_color(accent.unwrap_or(sp.text_strong))
                        .child(v),
                )
                .into_any_element()
        };

        let (activity_text, activity_color) = match stats.voice_activity {
            VoiceActivityState::SpeakingAndSoundboard => (
                label("Speaking · Soundboard", "Parlando · Soundboard"),
                Some(sp.green_fg),
            ),
            VoiceActivityState::Speaking => (dc_intl::tr("Speaking"), Some(sp.green_fg)),
            VoiceActivityState::Soundboard => (dc_intl::tr("Soundboard"), Some(sp.link_color)),
            VoiceActivityState::Deafened => (dc_intl::tr("Deafened"), Some(sp.red_fg)),
            VoiceActivityState::LocallyMuted => (
                label("Locally Muted", "Disattivato localmente"),
                Some(sp.red_fg),
            ),
            VoiceActivityState::Muted => (dc_intl::tr("Muted"), Some(sp.red_fg)),
            VoiceActivityState::Idle => (dc_intl::tr("Idle"), None),
        };

        let mut rows: Vec<AnyElement> = Vec::with_capacity(5);
        if let Some(secs) = stats.time_in_channel_secs {
            rows.push(row(
                label("Time in Channel", "Tempo nel canale"),
                contract::format_elapsed(secs),
                None,
            ));
        }
        rows.push(row(
            label("Voice Activity", "Attività vocale"),
            activity_text.to_owned(),
            activity_color,
        ));
        if let Some(q) = stats.received_voice {
            let lost_word = label("lost", "persi");
            rows.push(row(
                label("Received Voice (Local)", "Voce ricevuta (locale)"),
                format!(
                    "{} · {} {lost_word}",
                    contract::format_jitter_ms(q.jitter_ms),
                    q.packets_lost
                ),
                None,
            ));
        }
        if let Some(cam) = stats.camera {
            let cam_label = if cam.outbound {
                label("Camera (Outgoing)", "Fotocamera (in uscita)")
            } else {
                label("Camera (Received)", "Fotocamera (ricevuta)")
            };
            rows.push(row(
                cam_label,
                contract::format_resolution_fps_measured(cam.width, cam.height, cam.fps),
                None,
            ));
        }
        if let Some(share) = stats.screen_share {
            let share_label = if share.outbound {
                label("Screen Share (Outgoing)", "Condivisione (in uscita)")
            } else {
                label("Screen Share (Received)", "Condivisione (ricevuta)")
            };
            rows.push(row(
                share_label,
                contract::format_resolution_fps_measured(share.width, share.height, share.fps),
                None,
            ));
        }

        let no_telemetry = stats.time_in_channel_secs.is_none()
            && stats.received_voice.is_none()
            && stats.camera.is_none()
            && stats.screen_share.is_none();

        div()
            .id(SharedString::from(format!(
                "showcase-live-stats-{}",
                data.user_id
            )))
            .p(px(12.))
            .rounded(px(12.))
            .border_1()
            .border_color(sp.panel_border)
            .bg(sp.panel_bg)
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(section_heading(
                label("Live Statistics", "Statistiche live"),
                sp.text_muted,
            ))
            .children(rows)
            .when(no_telemetry, |d| {
                d.child(
                    div()
                        .text_size(px(11.))
                        .text_color(sp.text_muted)
                        .child(label(
                            "No live telemetry available at this client.",
                            "Nessuna telemetria live disponibile su questo client.",
                        )),
                )
            })
            .into_any_element()
    }

    fn showcase_activity_card(
        &self,
        activity: &contract::ActivitySnapshot,
        sp: &ShowcasePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let artwork = activity.artwork_url.as_ref().and_then(|url| {
            let key = format!("voice-showcase:art:{url}");
            if let Some(image) = self.images.get(&key).cloned() {
                Some(
                    img(image)
                        .size(px(48.))
                        .rounded(px(8.))
                        .object_fit(ObjectFit::Cover)
                        .into_any_element(),
                )
            } else {
                self.want_image(key, url.to_string(), cx);
                None
            }
        });
        let fallback_glyph = if activity.is_spotify || activity.kind == ActivityKind::Listening {
            "activity_music"
        } else {
            "game_controller_link"
        };
        let elapsed = activity_elapsed_label(activity.started_ms);

        div()
            .p(px(12.))
            .rounded(px(12.))
            .border_1()
            .border_color(sp.panel_border)
            .bg(sp.panel_bg)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(section_heading(activity_verb(activity.kind), sp.text_muted))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(artwork.unwrap_or_else(|| {
                        div()
                            .flex_none()
                            .size(px(48.))
                            .rounded(px(8.))
                            .bg(sp.pill_bg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                gpui::svg()
                                    .path(format!("icons/{fallback_glyph}.svg"))
                                    .size(px(22.))
                                    .flex_none()
                                    .text_color(sp.text_subtle),
                            )
                            .into_any_element()
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight(600.))
                                    .text_color(sp.text_strong)
                                    .child(activity.name.clone()),
                            )
                            .when_some(activity.details.clone(), |d, details| {
                                d.child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.))
                                        .text_color(sp.text_muted)
                                        .child(details),
                                )
                            })
                            .when_some(activity.state.clone(), |d, state| {
                                d.child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.))
                                        .text_color(sp.text_muted)
                                        .child(state),
                                )
                            })
                            .when_some(elapsed, |d, time| {
                                d.child(
                                    div()
                                        .text_size(px(11.))
                                        .font_weight(FontWeight(500.))
                                        .text_color(if activity.is_spotify {
                                            if sp.is_light {
                                                rgb(0x138A3E)
                                            } else {
                                                rgb(0x1DB954)
                                            }
                                        } else {
                                            sp.text_muted
                                        })
                                        .child(time),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    fn cosmetics_indicator(
        &self,
        data: &FocusedParticipantData,
        sp: &ShowcasePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let items = cosmetics_active_items(&data.cosmetics);
        if items.is_empty() {
            return None;
        }
        let tip_text = items.join(" · ");
        let count = items.len();
        let swatch = data.cosmetics.theme_colors;
        let pill = div()
            .id(SharedString::from(format!(
                "showcase-cosmetics-dot-{}",
                data.user_id
            )))
            .h(px(22.))
            .px(px(7.))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(5.))
            .rounded_full()
            .border_1()
            .border_color(sp.pill_border)
            .bg(sp.pill_bg)
            .text_size(px(11.))
            .font_weight(FontWeight(600.))
            .text_color(sp.text_muted)
            .when_some(swatch, |d, [a, b]| {
                d.child(
                    div()
                        .flex_none()
                        .size(px(9.))
                        .rounded_full()
                        .bg(linear_gradient(
                            135.,
                            linear_color_stop(rgb(a), 0.),
                            linear_color_stop(rgb(b), 1.),
                        )),
                )
            })
            .child(
                gpui::svg()
                    .path("icons/theme_palette.svg")
                    .size(px(12.))
                    .flex_none()
                    .text_color(sp.text_muted),
            )
            .child(count.to_string());
        Some(
            self.with_tip(
                format!("showcase-cosmetics-tip-{}", data.user_id),
                Tip::body(crate::ui::tooltip::Body::Text(tip_text.into()), Side::Top),
                pill,
                cx,
            )
            .into_any_element(),
        )
    }

    fn showcase_controls_section(
        &self,
        data: &FocusedParticipantData,
        sp: &ShowcasePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let uid = data.user_id;
        let audio = &data.audio;
        let cosmetics_badge = self.cosmetics_indicator(data, sp, cx);

        if data.is_me {
            let muted = audio.self_mute || audio.muted;
            let deafened = audio.self_deaf || audio.deafened;
            let streaming = data.stream.active && !data.stream.ended;
            let local_on = crate::plugin_on!("LocalCosmetics");
            return div()
                .flex_none()
                .p(px(12.))
                .rounded(px(12.))
                .border_1()
                .border_color(sp.panel_border)
                .bg(sp.panel_bg)
                .flex()
                .flex_col()
                .gap(px(9.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(section_heading(dc_intl::tr("Voice"), sp.text_muted))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .when_some(audio.dsp_mode_label.clone(), |d, dsp| {
                                    d.child(
                                        div()
                                            .h(px(22.))
                                            .px(px(7.))
                                            .flex()
                                            .items_center()
                                            .gap(px(4.))
                                            .rounded_full()
                                            .border_1()
                                            .border_color(sp.pill_border)
                                            .bg(sp.pill_bg)
                                            .text_size(px(10.))
                                            .font_weight(FontWeight(600.))
                                            .text_color(sp.text_default)
                                            .child(
                                                gpui::svg()
                                                    .path("icons/voice_krisp.svg")
                                                    .size(px(11.))
                                                    .flex_none()
                                                    .text_color(sp.link_color),
                                            )
                                            .child(dsp),
                                    )
                                })
                                .children(cosmetics_badge),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(
                            action_pill(
                                "showcase-self-mute",
                                dc_intl::tr(if muted { "Unmute" } else { "Mute" }),
                                if muted {
                                    "voice_member_muted"
                                } else {
                                    "cp_mic"
                                },
                                if muted { sp.red_bg } else { sp.btn_bg },
                                if muted { sp.red_hover } else { sp.btn_hover },
                                if muted { sp.red_fg } else { sp.btn_fg },
                                if muted { sp.red_border } else { sp.btn_border },
                                36.,
                            )
                            .flex_1()
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_self_mute(cx);
                            })),
                        )
                        .child(
                            action_pill(
                                "showcase-self-deaf",
                                dc_intl::tr(if deafened { "Undeafen" } else { "Deafen" }),
                                if deafened {
                                    "headphones_deafened"
                                } else {
                                    "headphones"
                                },
                                if deafened { sp.red_bg } else { sp.btn_bg },
                                if deafened { sp.red_hover } else { sp.btn_hover },
                                if deafened { sp.red_fg } else { sp.btn_fg },
                                if deafened {
                                    sp.red_border
                                } else {
                                    sp.btn_border
                                },
                                36.,
                            )
                            .flex_1()
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_self_deaf(cx);
                            })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(
                            action_pill(
                                "showcase-self-stream",
                                dc_intl::tr("Share Screen"),
                                "clips_screen",
                                if streaming { sp.green_bg } else { sp.btn_bg },
                                if streaming {
                                    sp.green_hover
                                } else {
                                    sp.btn_hover
                                },
                                if streaming { sp.green_fg } else { sp.btn_fg },
                                if streaming {
                                    sp.green_border
                                } else {
                                    sp.btn_border
                                },
                                36.,
                            )
                            .flex_1()
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_go_live(cx);
                            })),
                        )
                        .child(
                            action_pill(
                                "showcase-voice-settings",
                                dc_intl::tr("Voice Settings"),
                                "settings_voice_video",
                                sp.btn_bg,
                                sp.btn_hover,
                                sp.btn_fg,
                                sp.btn_border,
                                36.,
                            )
                            .flex_1()
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_settings_section("Voice & Video", cx);
                            })),
                        ),
                )
                .child(if local_on {
                    action_pill(
                        "showcase-customize-look",
                        dc_intl::tr("Customize"),
                        "theme_palette",
                        sp.cta_bg,
                        sp.cta_hover,
                        sp.cta_fg,
                        sp.cta_border,
                        36.,
                    )
                    .w_full()
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_decorations(None, cx);
                    }))
                } else {
                    action_pill(
                        "showcase-edit-profile",
                        dc_intl::t("s5vZlQ"),
                        "msg_edit",
                        sp.cta_bg,
                        sp.cta_hover,
                        sp.cta_fg,
                        sp.cta_border,
                        36.,
                    )
                    .w_full()
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_profile_editor(cx);
                    }))
                })
                .into_any_element();
        }

        let max_pct = audio.volume_max_percent.max(100);
        let vol_pct = volume_factor_to_percent(audio.volume_factor, max_pct);
        let local_mute = audio.local_mute;
        let auto_level = audio.auto_level;
        let cur_factor = audio.volume_factor;
        let dec_pct = vol_pct.saturating_sub(10);
        let inc_pct = vol_pct.saturating_add(10).min(max_pct);
        let dec_factor = volume_percent_to_factor(dec_pct, max_pct);
        let inc_factor = volume_percent_to_factor(inc_pct, max_pct);
        let show_edit = crate::plugin_on!("LocalCosmetics") && data.cosmetics.editable;

        let slider = self.menu_slider_row(
            MenuSliderConfig {
                id: format!("voice-showcase-vol-{uid}").into(),
                label: dc_intl::tr("User Volume").to_owned(),
                min: 0,
                max: max_pct,
                value: vol_pct,
                palette: if sp.is_light {
                    ThemePalette::Light
                } else {
                    ThemePalette::Midnight
                },
                format: menu_slider::percent_format(),
                on_change: Rc::new(move |this, pct, cx| {
                    let factor = volume_percent_to_factor(pct, max_pct);
                    this.set_user_mix(uid, factor, local_mute);
                    cx.notify();
                }),
            },
            cx,
        );

        div()
            .flex_none()
            .p(px(12.))
            .rounded(px(12.))
            .border_1()
            .border_color(sp.panel_border)
            .bg(sp.panel_bg)
            .flex()
            .flex_col()
            .gap(px(9.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(section_heading(dc_intl::tr("Audio"), sp.text_muted))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .children(cosmetics_badge)
                            .child(
                                div()
                                    .min_w(px(36.))
                                    .text_right()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight(700.))
                                    .text_color(sp.text_strong)
                                    .child(format!("{vol_pct}%")),
                            )
                            .child(
                                small_step_button(
                                    format!("showcase-vol-dec-{uid}"),
                                    "-10%",
                                    false,
                                    sp,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_user_mix(uid, dec_factor, local_mute);
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                small_step_button(
                                    format!("showcase-vol-reset-{uid}"),
                                    "100%",
                                    vol_pct == 100,
                                    sp,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_user_mix(uid, 1.0, local_mute);
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                small_step_button(
                                    format!("showcase-vol-inc-{uid}"),
                                    "+10%",
                                    false,
                                    sp,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_user_mix(uid, inc_factor, local_mute);
                                        cx.notify();
                                    },
                                )),
                            ),
                    ),
            )
            .child(slider)
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        action_pill(
                            format!("showcase-auto-level-{uid}"),
                            dc_intl::tr("Auto"),
                            if auto_level {
                                "checkbox_check"
                            } else {
                                "voice_view_channel"
                            },
                            if auto_level { sp.green_bg } else { sp.btn_bg },
                            if auto_level {
                                sp.green_hover
                            } else {
                                sp.btn_hover
                            },
                            if auto_level { sp.green_fg } else { sp.btn_fg },
                            if auto_level {
                                sp.green_border
                            } else {
                                sp.btn_border
                            },
                            34.,
                        )
                        .flex_1()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_auto_level(uid);
                            cx.notify();
                        })),
                    )
                    .child(
                        action_pill(
                            format!("showcase-local-mute-{uid}"),
                            dc_intl::tr(if local_mute { "Unmute" } else { "Mute" }),
                            if local_mute {
                                "overlay_server_muted"
                            } else {
                                "voice_member_muted"
                            },
                            if local_mute { sp.red_bg } else { sp.btn_bg },
                            if local_mute {
                                sp.red_hover
                            } else {
                                sp.btn_hover
                            },
                            if local_mute { sp.red_fg } else { sp.btn_fg },
                            if local_mute {
                                sp.red_border
                            } else {
                                sp.btn_border
                            },
                            34.,
                        )
                        .flex_1()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.set_user_mix(uid, cur_factor, !local_mute);
                            cx.notify();
                        })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        action_pill(
                            format!("showcase-message-{uid}"),
                            dc_intl::t("BAB0yK"),
                            "chat_bubble",
                            sp.cta_bg,
                            sp.cta_hover,
                            sp.cta_fg,
                            sp.cta_border,
                            34.,
                        )
                        .flex_1()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_dm_with(uid, cx);
                        })),
                    )
                    .child(
                        action_pill(
                            format!("showcase-full-profile-{uid}"),
                            dc_intl::t("+Xp3hq"),
                            "dm_profile",
                            sp.btn_bg,
                            sp.btn_hover,
                            sp.btn_fg,
                            sp.btn_border,
                            34.,
                        )
                        .flex_1()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_full_profile_modal(uid, cx);
                        })),
                    )
                    .when(show_edit, |d| {
                        d.child(
                            action_pill(
                                format!("showcase-edit-look-{uid}"),
                                dc_intl::tr("Customize"),
                                "theme_palette",
                                sp.btn_bg,
                                sp.btn_hover,
                                sp.btn_fg,
                                sp.btn_border,
                                34.,
                            )
                            .flex_1()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_decorations_for(uid, None, cx);
                                },
                            )),
                        )
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::profile_frames::LayerKind;
    use crate::ui::profile_theme::blend_over;

    fn rel_lum(c: Rgba) -> f32 {
        let lin = |v: f32| {
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    }

    fn contrast(fg: Rgba, bg: Rgba) -> f32 {
        let l1 = rel_lum(fg);
        let l2 = rel_lum(bg);
        let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn showcase_layout_switches_columns_at_breakpoint() {
        let narrow = compute_showcase_layout(800., 640.);
        assert!(!narrow.two_column);
        assert!(narrow.scrollable);
        assert_eq!(narrow.hero_width, narrow.card_width);
        assert!(narrow.card_width <= 620.);

        let exact = compute_showcase_layout(980., 640.);
        assert!(exact.two_column);
        assert!(!exact.scrollable);
        assert!((exact.hero_width + exact.info_width - exact.card_width).abs() < 0.01);

        let hd = compute_showcase_layout(1280., 720.);
        assert!(hd.two_column);
        assert!(hd.card_width <= 960.);
        assert_eq!(hd.avatar_px, 120.);

        let fhd = compute_showcase_layout(1920., 1080.);
        assert!(fhd.two_column);
        assert_eq!(fhd.card_width, 960.);
        assert_eq!(fhd.card_height, 580.);
        assert!(fhd.hero_width >= 330. && fhd.hero_width <= 380.);
    }

    #[test]
    fn showcase_layout_handles_short_and_tiny_viewports() {
        let short = compute_showcase_layout(1280., 400.);
        assert!(short.two_column);
        assert!(short.scrollable);
        assert_eq!(short.avatar_px, 96.);
        assert!(short.card_height > 0. && short.card_height <= 400.);

        let tiny = compute_showcase_layout(200., 180.);
        assert!(!tiny.two_column);
        assert!(tiny.scrollable);
        assert!(tiny.card_width > 0. && tiny.card_height > 0.);
        assert!(tiny.banner_height > 0.);
    }

    #[test]
    fn showcase_palette_applies_dark_profile_theme_and_high_contrast() {
        // Forest green theme
        let forest_pt = ProfileTheme::new((0x14532D, 0x052E16), None, Theme::Dark, false);
        let forest = derive_showcase_palette(Some(forest_pt), Theme::Dark);
        assert!(forest.themed);
        assert!(!forest.is_light);
        assert_ne!(forest.grad_top, rgb(0x1C1F27));
        assert!(forest.grad_top.g > forest.grad_top.r);
        assert_eq!(forest.avatar_cutout, forest.grad_top);
        assert_eq!(forest.cta_bg, forest_pt.button);
        assert!(contrast(forest.text_strong, forest.grad_top) >= 4.5);
        assert!(
            contrast(
                forest.text_strong,
                blend_over(forest.grad_top, forest.panel_bg)
            ) >= 4.5
        );

        // Crimson eclipse theme
        let crimson_pt = ProfileTheme::new((0x881337, 0x1E0A16), None, Theme::Dark, false);
        let crimson = derive_showcase_palette(Some(crimson_pt), Theme::Dark);
        assert!(crimson.themed);
        assert!(!crimson.is_light);
        assert!(crimson.grad_top.r > crimson.grad_top.g);
        assert_eq!(crimson.avatar_cutout, crimson.grad_top);
        assert_eq!(crimson.cta_bg, crimson_pt.button);
        assert!(contrast(crimson.text_strong, crimson.grad_top) >= 4.5);
        assert!(
            contrast(
                crimson.text_strong,
                blend_over(crimson.grad_top, crimson.panel_bg)
            ) >= 4.5
        );
    }

    #[test]
    fn showcase_palette_applies_light_profile_theme_with_dark_text() {
        let light_pt = ProfileTheme::new((0xE0F2FE, 0xFCE7F3), None, Theme::Dark, false);
        let light = derive_showcase_palette(Some(light_pt), Theme::Dark);
        assert!(light.themed);
        assert!(light.is_light);
        assert!(rel_lum(light.text_strong) < 0.2);
        assert!(light.panel_bg.r > 0.9 && light.panel_bg.g > 0.9 && light.panel_bg.b > 0.9);
        assert!(contrast(light.text_strong, light.grad_top) >= 4.5);
        assert!(
            contrast(
                light.text_strong,
                blend_over(light.grad_top, light.panel_bg)
            ) >= 4.5
        );
    }

    #[test]
    fn showcase_palette_falls_back_cleanly_when_unthemed() {
        let dark = derive_showcase_palette(None, Theme::Dark);
        assert!(!dark.themed);
        assert!(!dark.is_light);
        assert_eq!(dark.avatar_cutout, dark.grad_top);
        assert!(contrast(dark.text_strong, dark.grad_top) >= 4.5);

        let light = derive_showcase_palette(None, Theme::Light);
        assert!(!light.themed);
        assert!(light.is_light);
        assert_eq!(light.avatar_cutout, light.grad_top);
        assert!(contrast(light.text_strong, light.grad_top) >= 4.5);
    }

    #[test]
    fn frame_safe_margins_stay_bounded_and_reserve_bottom_inset_for_front_bottom_staples() {
        let frame = Frame {
            sku: "123".into(),
            layers: vec![crate::ui::profile_frames::Layer {
                id: "bot".into(),
                kind: LayerKind::Staple,
                front: true,
                anchor: Anchor::Bottom,
                responsive: false,
            }],
            inner_width: 1200.,
            overflow_top: 240.,
            overflow_bottom: 120.,
            overflow_horizontal: 60.,
        };
        let portrait = compute_frame_safe_margins(Some(&frame), 360., 960., 640.);
        assert!((portrait.top - 72.).abs() < 0.01);
        assert!((portrait.bottom - 36.).abs() < 0.01);
        assert!((portrait.side - 18.).abs() < 0.01);
        assert_eq!(portrait.inner_bottom_pad, 18.);

        let wide_clamped = compute_frame_safe_margins(Some(&frame), 1200., 600., 400.);
        assert!(wide_clamped.top <= 72.);
        assert!(wide_clamped.bottom <= 48.);
        assert!(wide_clamped.side <= 36.);

        let none = compute_frame_safe_margins(None, 360., 960., 640.);
        assert_eq!(none, FrameSafeMargins::default());
    }

    #[test]
    fn cosmetics_active_items_summarizes_cleanly() {
        assert!(cosmetics_active_items(&CosmeticsSummary::default()).is_empty());
        let summary = CosmeticsSummary {
            has_banner: true,
            banner_animated: true,
            has_nameplate: true,
            has_effect: true,
            has_frame: true,
            has_name_style: true,
            theme_colors: Some([0x14532D, 0x052E16]),
            synced_status: Some("Synced".into()),
            editable: true,
        };
        let items = cosmetics_active_items(&summary);
        assert_eq!(items.len(), 6);
        assert!(items.iter().all(|s| !s.is_empty()));
        assert!(!items.contains(&"Synced"));
    }

    #[test]
    fn cycle_target_wraps_forward_backward_and_ignores_degenerate_lists() {
        let ids = [10, 20, 30];
        assert_eq!(cycle_target(&ids, 10, 1), Some(20));
        assert_eq!(cycle_target(&ids, 30, 1), Some(10));
        assert_eq!(cycle_target(&ids, 10, -1), Some(30));
        assert_eq!(cycle_target(&ids, 20, -1), Some(10));
        assert_eq!(cycle_target(&ids, 10, 4), Some(20));
        assert_eq!(cycle_target(&ids, 10, -4), Some(30));
        assert_eq!(cycle_target(&ids, 99, 1), None);
        assert_eq!(cycle_target(&[10], 10, 1), None);
        assert_eq!(cycle_target(&[], 10, 1), None);
    }

    #[test]
    fn volume_slider_math_clamps_including_volume_booster() {
        assert_eq!(volume_factor_to_percent(0.0, 200), 0);
        assert_eq!(volume_factor_to_percent(-1.0, 200), 0);
        assert_eq!(volume_factor_to_percent(f32::NAN, 200), 0);
        assert_eq!(volume_factor_to_percent(1.0, 200), 100);
        assert_eq!(volume_percent_to_factor(0, 200), 0.0);
        assert_eq!(volume_percent_to_factor(100, 200), 1.0);

        // Standard 200% clamp
        assert_eq!(volume_factor_to_percent(5.0, 200), 200);
        assert_eq!(
            volume_percent_to_factor(250, 200),
            volume_percent_to_factor(200, 200)
        );

        // VolumeBooster (>200%, e.g. 400%)
        let boosted = volume_percent_to_factor(300, 400);
        assert!(boosted > 2.0);
        assert_eq!(volume_factor_to_percent(boosted, 400), 300);
        assert_eq!(
            volume_percent_to_factor(500, 400),
            volume_percent_to_factor(400, 400)
        );
    }
}
