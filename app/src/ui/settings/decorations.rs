//! Ultra user-friendly 3-tab Cosmetics Studio (`Studio` / `Outfits` / `Friends & Sync`).
//! Preserves 100% compatibility with `gravecord-decor:v1:` codes, attachment banner sharing,
//! click-through effects/frames, and `LocalCosmetics` opt-in gating.
use crate::editor::{Editor, EditorEvent};
use crate::plugins::local_cosmetics::{
    decode_share, is_safe_http_url, set_setting, sharing_enabled,
};
use crate::ui::{
    Root, color,
    local_cosmetics::{CatalogFilter, MediaHydration, StudioSection, assets, catalog},
    name_styles,
    profile_editor::Kind,
    profile_frames::{Frame, FrameSurface, layer_key},
    profile_theme::ProfileTheme,
    scrollbar,
};
use dc_state::{
    Id, User,
    collectibles::{AvatarDecoration, Nameplate},
};
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, FontWeight, IntoElement, Render, SharedString,
    Window, div, img, linear_color_stop, linear_gradient, prelude::*, px, rgba,
};

struct StudioTooltip(SharedString);

impl Render for StudioTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(280.))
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

fn preview_missing(ready: bool, pending: bool) -> bool {
    !ready && !pending
}

#[test]
fn fallback_preview_only_reports_exhausted_chains() {
    assert!(!preview_missing(true, false));
    assert!(!preview_missing(false, true));
    assert!(!preview_missing(true, true));
    assert!(preview_missing(false, false));
}

fn outfit_width(width: f32) -> f32 {
    let columns = ((width + 10.) / 230.).floor().max(1.);
    ((width + 10.) / columns - 10.).floor().clamp(1., 260.)
}

fn effect_rect(w: f32, h: f32) -> (f32, f32) {
    let width = w.min(h * 300. / 468.);
    (width, width * 468. / 300.)
}
fn mock_rect(w: f32, h: f32, f: Option<&Frame>) -> (f32, f32, f32) {
    let mut width = w - 36.;
    let mut top = 18f32;
    let mut bottom = 18f32;
    if let Some(f) = f {
        let scale = f.scale(1.);
        width = width.min((w - 4.) / (1. + 2. * scale * f.overflow_horizontal));
        width = width.min((h - 60.) / (scale * (f.overflow_top + f.overflow_bottom)).max(0.01));
        top = top.max(2. + f.overflow_top * f.scale(width));
        bottom = bottom.max(2. + f.overflow_bottom * f.scale(width));
    }
    (width, top, h - top - bottom)
}
const PAGE: usize = 32;
const FIELD_SEARCH: usize = 0;
const FIELD_MANUAL: usize = 1;
pub(super) const FIELD_IMPORT: usize = 2;
const FIELD_PRESET: usize = 3;
const FIELD_BANNER_URL: usize = 4;
const FIELD_PRESET_RENAME: usize = 5;
const FIELD_AVATAR_URL: usize = 6;
pub(super) const FIELD_FRIENDS_SEARCH: usize = 7;

const TABS: [(Kind, &str); 4] = [
    (Kind::Decoration, "Avatar Deco"),
    (Kind::Nameplate, "Nameplates"),
    (Kind::Effect, "Effects"),
    (Kind::Frame, "Frames"),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CatalogGridLayout {
    pub cols: usize,
    pub tile_w: f32,
    pub visual_w: f32,
    pub visual_h: f32,
}

/// Computes responsive grid columns and aspect-preserving preview dimensions per catalog kind.
/// Nameplates get 2–3 wide horizontal strips matching Discord member-row proportions (~3.4:1–4.4:1)
/// instead of being squished inside narrow 4-column squares.
pub(crate) fn catalog_grid_layout(kind: Kind, container_w: f32) -> CatalogGridLayout {
    let safe_w = container_w.max(240.);
    let gap = 8.;
    let pad = 12.; // 6px inner horizontal padding on each side
    match kind {
        Kind::Nameplate => {
            let cols = if safe_w >= 780. {
                3
            } else if safe_w >= 440. {
                2
            } else {
                1
            };
            let tile_w = ((safe_w + gap) / cols as f32).floor() - gap;
            let visual_w = (tile_w - pad).max(120.);
            let visual_h = (visual_w / 3.9).clamp(56., 68.).round();
            CatalogGridLayout {
                cols,
                tile_w,
                visual_w,
                visual_h,
            }
        }
        Kind::Decoration => {
            let cols = (safe_w / 142.).floor().clamp(2., 5.) as usize;
            let tile_w = ((safe_w + gap) / cols as f32).floor() - gap;
            let visual_w = (tile_w - pad).max(80.);
            CatalogGridLayout {
                cols,
                tile_w,
                visual_w,
                visual_h: visual_w,
            }
        }
        Kind::Effect => {
            let cols = (safe_w / 156.).floor().clamp(2., 4.) as usize;
            let tile_w = ((safe_w + gap) / cols as f32).floor() - gap;
            let visual_w = (tile_w - pad - 4.).max(96.);
            let visual_h = (visual_w * 1.48).clamp(156., 236.).round();
            CatalogGridLayout {
                cols,
                tile_w,
                visual_w,
                visual_h,
            }
        }
        Kind::Frame => {
            let cols = (safe_w / 156.).floor().clamp(2., 4.) as usize;
            let tile_w = ((safe_w + gap) / cols as f32).floor() - gap;
            let visual_w = (tile_w - pad - 4.).max(96.);
            let visual_h = (visual_w * 1.15).clamp(124., 184.).round();
            CatalogGridLayout {
                cols,
                tile_w,
                visual_w,
                visual_h,
            }
        }
    }
}

fn snowflake_member_since(id: Id) -> String {
    let discord_epoch_ms: i64 = 1_420_070_400_000;
    let ms = ((id >> 22) as i64).saturating_add(discord_epoch_ms);
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|dt| dt.format("%b %d, %Y").to_string())
        .unwrap_or_else(|| "Discord Member".to_owned())
}

fn studio_hover(current: Option<(Kind, Id)>, tile: (Kind, Id), inside: bool) -> Option<(Kind, Id)> {
    if inside {
        Some(tile)
    } else {
        current.filter(|v| *v != tile)
    }
}

fn preview_effect(hover: Option<(Kind, Id)>, equipped: Option<Id>) -> Option<Id> {
    match hover {
        Some((Kind::Effect, id)) => Some(id),
        _ => equipped,
    }
}

#[test]
fn decorations_hover_precedence_and_stale_leave() {
    let a = (Kind::Effect, 1);
    let b = (Kind::Effect, 2);
    let current = studio_hover(Some(a), b, true);
    let kept = studio_hover(current, a, false);
    assert_eq!(preview_effect(kept, Some(3)), Some(2));
    assert_eq!(
        preview_effect(studio_hover(kept, b, false), Some(3)),
        Some(3)
    );
}

fn status_dot_color(status: &str) -> u32 {
    match status {
        "idle" => 0xf0b232ff,
        "dnd" => 0xf23f43ff,
        "invisible" | "offline" => 0x80848eff,
        _ => 0x23a559ff,
    }
}

// GPUI's overflow clip is rectangular. Cover the four corners after painting
// all media, including animated frames, without adding an interactive hitbox.
fn preview_corners() -> impl IntoElement {
    use gpui::{PathBuilder, canvas, point};
    canvas(
        |_, _, _| (),
        |bounds, (), window, _| {
            let fill = super::client_theme::solid("--background-base-low");
            for (x, dx) in [(bounds.left(), 16.), (bounds.right(), -16.)] {
                for (y, dy) in [(bounds.top(), 16.), (bounds.bottom(), -16.)] {
                    let mut cut = PathBuilder::fill();
                    cut.move_to(point(x + px(dx), y));
                    cut.cubic_bezier_to(
                        point(x, y + px(dy)),
                        point(x + px(dx * 0.447_715_2), y),
                        point(x, y + px(dy * 0.447_715_2)),
                    );
                    cut.line_to(point(x, y));
                    cut.close();
                    if let Ok(path) = cut.build() {
                        window.paint_path(path, fill);
                    }
                }
            }
        },
    )
    .absolute()
    .inset_0()
}

pub(super) fn pill_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    primary: bool,
    disabled: bool,
    action: impl Fn(&mut Root, &mut Context<Root>) + 'static,
    cx: &mut Context<Root>,
) -> AnyElement {
    let mut el = div()
        .id(id.into())
        .flex_none()
        .whitespace_nowrap()
        .rounded(px(7.))
        .px(px(11.))
        .py(px(7.))
        .bg(if primary && !disabled {
            rgba(0x5865f2ff).into()
        } else if disabled {
            rgba(0xffffff0a).into()
        } else {
            color("--background-mod-normal")
        })
        .text_color(if primary && !disabled {
            rgba(0xffffffff).into()
        } else if disabled {
            color("--text-subtle")
        } else {
            color("--text-strong")
        })
        .text_size(px(12.))
        .font_weight(FontWeight(600.))
        .child(label.into());
    if !disabled {
        el = el
            .cursor_pointer()
            .hover(|s| {
                s.bg(if primary {
                    rgba(0x4752c4ff)
                } else {
                    rgba(0x5865f2aa)
                })
            })
            .on_click(cx.listener(move |this, _, _, cx| action(this, cx)));
    }
    el.into_any_element()
}

pub(super) fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    active: bool,
    action: impl Fn(&mut Root, &mut Context<Root>) + 'static,
    cx: &mut Context<Root>,
) -> AnyElement {
    pill_button(id, label, active, false, action, cx)
}

pub(super) fn danger_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    action: impl Fn(&mut Root, &mut Context<Root>) + 'static,
    cx: &mut Context<Root>,
) -> AnyElement {
    div()
        .id(id.into())
        .flex_none()
        .cursor_pointer()
        .rounded(px(7.))
        .px(px(10.))
        .py(px(6.))
        .bg(rgba(0xda373c26))
        .hover(|s| s.bg(rgba(0xda373c55)))
        .text_color(rgba(0xff8c90ff))
        .text_size(px(12.))
        .font_weight(FontWeight(600.))
        .child(label.into())
        .on_click(cx.listener(move |this, _, _, cx| action(this, cx)))
        .into_any_element()
}

pub(super) fn chip(label: impl Into<SharedString>, bg_hex: u32, fg_hex: u32) -> gpui::Div {
    div()
        .flex_none()
        .px(px(7.))
        .py(px(2.))
        .rounded_full()
        .bg(rgba(bg_hex))
        .text_size(px(11.))
        .font_weight(FontWeight(600.))
        .text_color(rgba(fg_hex))
        .child(label.into())
}

pub(super) fn row() -> gpui::Div {
    div().flex().flex_wrap().items_center().gap(px(6.))
}

pub(super) fn field(editor: Entity<Editor>) -> gpui::Div {
    div()
        .flex_1()
        .min_w(px(120.))
        .h(px(34.))
        .px(px(10.))
        .flex()
        .items_center()
        .rounded(px(7.))
        .bg(color("--background-base-lower"))
        .border_1()
        .border_color(color("--border-subtle"))
        .child(div().w_full().overflow_hidden().child(editor))
}

pub(super) fn card_box() -> gpui::Div {
    div()
        .p(px(12.))
        .rounded(px(10.))
        .bg(color("--background-base-lower"))
        .border_1()
        .border_color(color("--border-subtle"))
        .flex()
        .flex_col()
        .gap(px(10.))
}

fn hero_pill(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    action: impl Fn(&mut Root, &mut Context<Root>) + 'static,
    cx: &mut Context<Root>,
) -> AnyElement {
    div()
        .id(id.into())
        .flex_none()
        .cursor_pointer()
        .px(px(7.))
        .py(px(3.))
        .rounded_full()
        .bg(rgba(0x0b0d1488))
        .border_1()
        .border_color(rgba(0xffffff20))
        .hover(|s| {
            s.bg(rgba(0x5865f2ee))
                .border_color(rgba(0xffffff66))
                .text_color(rgba(0xffffffff))
        })
        .text_size(px(10.))
        .font_weight(FontWeight(650.))
        .text_color(rgba(0xffffffd8))
        .child(label.into())
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            action(this, cx);
        }))
        .into_any_element()
}

fn uniform_action_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    primary: bool,
    disabled: bool,
    action: impl Fn(&mut Root, &mut Context<Root>) + 'static,
    cx: &mut Context<Root>,
) -> gpui::Stateful<gpui::Div> {
    let mut el = div()
        .id(id.into())
        .h(px(32.))
        .px(px(6.))
        .rounded(px(7.))
        .flex()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .overflow_hidden()
        .bg(if primary && !disabled {
            rgba(0x5865f2ff).into()
        } else if disabled {
            rgba(0xffffff0a).into()
        } else {
            color("--background-mod-normal")
        })
        .text_color(if primary && !disabled {
            rgba(0xffffffff).into()
        } else if disabled {
            color("--text-subtle")
        } else {
            color("--text-strong")
        })
        .text_size(px(11.5))
        .font_weight(FontWeight(600.))
        .child(div().truncate().child(label.into()));
    if !disabled {
        el = el
            .cursor_pointer()
            .hover(|s| {
                s.bg(if primary {
                    rgba(0x4752c4ff)
                } else {
                    rgba(0x5865f2aa)
                })
            })
            .on_click(cx.listener(move |this, _, _, cx| action(this, cx)));
    }
    el
}

impl Root {
    fn is_broken_observed_card(&self, card: &catalog::Card, animate: bool) -> bool {
        if !card.is_observed_fallback() {
            return false;
        }
        match card.kind {
            Kind::Frame => {
                !self.local.catalog.frames.contains_key(&card.sku) && card.picture.is_empty()
            }
            Kind::Effect => {
                let candidates = catalog::effect_preview_urls(
                    card,
                    self.local.catalog.effects.get(&card.sku),
                );
                candidates.is_empty()
                    || candidates.iter().all(|url| {
                        let key = format!("local-preview:{url}");
                        !self.images.contains_key(&key) && self.image_has_failed(&key)
                    })
            }
            Kind::Decoration => {
                let motion = animate.then(|| catalog::art(card.sku, true));
                let preset = card
                    .asset
                    .as_deref()
                    .filter(|a| {
                        !a.is_empty()
                            && a.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    })
                    .map(|a| {
                        format!(
                            "https://cdn.discordapp.com/avatar-decoration-presets/{a}.png?size=160&passthrough={animate}"
                        )
                    });
                let candidates: Vec<String> = [motion, preset, Some(card.picture.clone())]
                    .into_iter()
                    .flatten()
                    .filter(|url| catalog::is_allowed_cdn_url(url))
                    .collect();
                candidates.is_empty()
                    || candidates.iter().all(|url| {
                        let key = format!("local-preview:{url}");
                        !self.images.contains_key(&key) && self.image_has_failed(&key)
                    })
            }
            Kind::Nameplate => {
                let candidates: Vec<String> = [
                    animate.then(|| catalog::art(card.sku, true)),
                    Some(card.picture.clone()),
                ]
                .into_iter()
                .flatten()
                .filter(|url| catalog::is_allowed_cdn_url(url))
                .collect();
                candidates.is_empty()
                    || candidates.iter().all(|url| {
                        let key = format!("local-preview:{url}");
                        !self.images.contains_key(&key) && self.image_has_failed(&key)
                    })
            }
        }
    }

    pub(in crate::ui) fn open_decorations(&mut self, kind: Option<Kind>, cx: &mut Context<Self>) {
        if !crate::plugin_on!("LocalCosmetics") {
            return;
        }
        self.local.tab = kind.or(self.local.tab);
        self.local.section = StudioSection::Studio;
        self.local.page = 0;
        if self.local.target.is_none() {
            self.local.target = self.stores.current_user.as_ref().map(|u| u.id);
        }
        if let Some(editor) = self.profile_editor.take() {
            self.local.returning = Some(editor);
        }
        if self.settings.is_none() {
            self.open_settings(cx);
        }
        if let Some(open) = self.settings.as_mut() {
            *open = super::Open::new(super::Page::Decorations);
        }
        self.sync_local_cosmetics(cx);
        cx.notify();
    }

    pub(in crate::ui) fn open_decorations_for(
        &mut self,
        target: Id,
        kind: Option<Kind>,
        cx: &mut Context<Self>,
    ) {
        if !crate::plugin_on!("LocalCosmetics") {
            return;
        }
        self.local.target = Some(target);
        self.open_decorations(kind, cx);
    }

    pub(super) fn select_local_target(&mut self, target: Id, cx: &mut Context<Self>) {
        self.local.target = Some(target);
        self.local.section = StudioSection::Studio;
        self.local.status.clear();
        cx.notify();
    }

    fn local_clear(&mut self, what: &str, cx: &mut Context<Self>) {
        let Some(target) = self.local_active_target() else {
            return;
        };
        if !self.local_target_editable(target) {
            self.local.status = "This friend's look is view-only.".to_owned();
            cx.notify();
            return;
        }
        let Some(mut c) = self.local_cosmetics_of_target(target).cloned() else {
            return;
        };
        if Some(target) == self.local.owner {
            self.push_local_undo(c.clone());
        }
        match what {
            "Avatar" => c.avatar_decoration = None,
            "Nameplate" => {
                c.nameplate_picture = None;
                c.nameplate_palette = None;
            }
            "Effect" => c.profile_effect_sku = None,
            "Frame" => c.profile_frame_sku = None,
            "Banner" => c.banner = None,
            _ => c = Default::default(),
        }
        self.local.reset_menu_open = false;
        self.save_local_target(target, c, cx);
    }

    fn local_manual(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.local_active_target() else {
            return;
        };
        if !self.local_target_editable(target) {
            self.local.status = "This friend's look is view-only.".to_owned();
            cx.notify();
            return;
        }
        let input = self.local.fields[FIELD_MANUAL]
            .read(cx)
            .text()
            .trim()
            .to_owned();
        let kind = self.local.tab.unwrap_or(Kind::Decoration);
        let id = input.parse::<u64>().ok().or_else(|| {
            input
                .split("/collectibles-shop/")
                .nth(1)?
                .split('/')
                .next()?
                .parse()
                .ok()
        });
        if let Some(id) = id.filter(|n| *n > 0) {
            self.local_equip(kind, id, cx);
            return;
        }
        let hash = !input.is_empty()
            && input.len() <= 128
            && input
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        let Some(mut c) = self.local_cosmetics_of_target(target).cloned() else {
            return;
        };
        if Some(target) == self.local.owner {
            self.push_local_undo(c.clone());
        }
        match kind {
            Kind::Decoration if hash || assets::valid(&input) => {
                c.avatar_decoration = Some(AvatarDecoration {
                    sku_id: 0,
                    asset: Some(input),
                    expires_at: None,
                })
            }
            Kind::Nameplate if assets::valid(&input) => {
                c.nameplate_picture = Some(input);
                c.nameplate_palette = None;
            }
            _ => {
                self.local.status =
                    "Enter an item ID or shop link. Avatar Deco also accepts an asset hash.".into();
                cx.notify();
                return;
            }
        }
        self.save_local_target(target, c, cx);
    }

    pub(super) fn local_import_text(&mut self, raw: &str, cx: &mut Context<Self>) {
        if !sharing_enabled() {
            set_setting("shareDecorations", true);
            self.sync_local_cosmetics(cx);
        }
        let Some(payload) = decode_share(raw) else {
            self.local.status =
                "That code doesn't look right. Paste a gravecord-decor:v1: code or JSON."
                    .to_owned();
            cx.notify();
            return;
        };
        let (applied, single_id) = self.apply_shared_payload(payload, None, cx);
        if applied == 0 {
            self.local.status = "No valid looks found in that code.".to_owned();
            cx.notify();
            return;
        }
        if let Some(uid) = single_id {
            self.local.target = Some(uid);
        }
        self.local.status = format!("Imported looks for {applied} friend(s)!");
        self.show_success_toast(format!("Imported {applied} look(s)!"), cx);
        cx.notify();
    }

    pub(super) fn local_copy_share(
        &mut self,
        group_pack: bool,
        to_chat: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.local_active_target() else {
            return;
        };
        if !group_pack && to_chat {
            match self.build_share_code_with_local_banner(target) {
                Ok((code, attachment, _)) => {
                    self.share_code_to_composer(code, attachment, cx);
                }
                Err(err) => {
                    self.local.status = err.clone();
                    self.put_app_toast(err, false, cx);
                    cx.notify();
                }
            }
            return;
        }
        let res = if group_pack {
            self.build_group_pack_code()
        } else {
            self.build_share_code_for(target)
        };
        match res {
            Ok((code, stripped_local)) => {
                if to_chat {
                    self.share_code_to_composer(code, None, cx);
                    if stripped_local {
                        self.local.status =
                            "Group pack sent without local image banners — share your look directly to attach yours."
                                .to_owned();
                        cx.notify();
                    }
                } else {
                    cx.write_to_clipboard(ClipboardItem::new_string(code));
                    self.local.status = if stripped_local {
                        "Share code copied! (Uploaded PC banners are attached automatically when you click Share Look to Server.)".to_owned()
                    } else {
                        "Share code copied!".to_owned()
                    };
                    self.show_success_toast("Share code copied!".to_owned(), cx);
                    cx.notify();
                }
            }
            Err(err) => {
                self.local.status = err.to_owned();
                cx.notify();
            }
        }
    }

    fn preview_user_for(&self, target_id: Id) -> User {
        if Some(target_id) == self.local.owner {
            return self.stores.current_user.clone().unwrap_or_default();
        }
        if let Some(known) = self.stores.users.get(&target_id) {
            return known.clone();
        }
        let label = self.local_user_label(target_id);
        User {
            id: target_id,
            username: label.clone(),
            global_name: Some(label),
            ..Default::default()
        }
    }

    pub(super) fn render_mini_avatar(&self, uid: Id, size_px: f32) -> AnyElement {
        let user = self.preview_user_for(uid);
        let (key, _) = self.guild_avatar_source_in(&user, None);
        if let Some(image) = self.images.get(&key).cloned() {
            img(image)
                .flex_none()
                .size(px(size_px))
                .rounded_full()
                .object_fit(gpui::ObjectFit::Cover)
                .into_any_element()
        } else {
            let initial = user
                .display_name()
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "?".to_owned());
            div()
                .flex_none()
                .size(px(size_px))
                .rounded_full()
                .bg(rgba(0x5865f2ff))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(size_px * 0.42))
                .font_weight(FontWeight(700.))
                .text_color(rgba(0xffffffff))
                .child(initial)
                .into_any_element()
        }
    }

    pub(super) fn publish_feedback(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.local.publishing;
        let mut feedback = div().flex().flex_col().text_size(px(12.));
        let busy = state.busy();
        if busy || (!state.status.is_empty() && state.errors.is_empty()) {
            let tint = if busy {
                rgba(0xa6b1ffff)
            } else {
                rgba(0x71dfa9ff)
            };
            feedback = feedback.child(
                row().child(
                    div()
                        .flex_none()
                        .rounded_full()
                        .px(px(9.))
                        .py(px(4.))
                        .bg(if busy {
                            rgba(0x5865f222)
                        } else {
                            rgba(0x23a55922)
                        })
                        .text_color(tint)
                        .font_weight(FontWeight(600.))
                        .child(if busy {
                            "Syncing…".to_owned()
                        } else {
                            state.status.clone()
                        }),
                ),
            );
        }
        if let Some((&(gid, cid), error)) = state.errors.first_key_value() {
            feedback = feedback.child(error.clone()).child(button(
                "sync-retry",
                "Retry",
                false,
                move |this, cx| this.publish_to_sync_channel(gid, cid, cx),
                cx,
            ));
        }
        feedback.into_any_element()
    }

    fn effective_preview_cosmetics(
        &self,
        target_id: Id,
    ) -> crate::plugins::local_cosmetics::UserCosmetics {
        let is_self = Some(target_id) == self.local.owner;
        let mut c = self
            .local_cosmetics_of_target(target_id)
            .cloned()
            .unwrap_or_default();
        if is_self && let Some((h_kind, h_id)) = self.local.hover_preview {
            let h_card = self.local.catalog.get(h_kind, h_id);
            match h_kind {
                Kind::Decoration => {
                    c.avatar_decoration = Some(AvatarDecoration {
                        sku_id: h_id,
                        asset: h_card.and_then(|x| x.asset.clone()),
                        expires_at: None,
                    });
                }
                Kind::Nameplate => {
                    c.nameplate_picture = Some(h_id.to_string());
                    c.nameplate_palette = h_card.and_then(|x| x.palette.clone());
                }
                Kind::Effect => {
                    c.profile_effect_sku =
                        preview_effect(self.local.hover_preview, c.profile_effect_sku)
                }
                Kind::Frame => c.profile_frame_sku = Some(h_id),
            }
        }
        c
    }

    pub(super) fn hydrate_studio_frame(&mut self, id: Id) -> Option<Frame> {
        let sku = id.to_string();
        self.request_frame_product(&sku);
        let frame = self.frame_of_sku(&sku)?;
        for l in &frame.layers {
            self.local.pins.insert(layer_key(&frame.sku, &l.id));
        }
        Some(frame)
    }
    pub(super) fn render_vertical_profile_preview(
        &self,
        target_id: Id,
        card_w: f32,
        target_editable: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let user = self.preview_user_for(target_id);
        let c = self.effective_preview_cosmetics(target_id);
        let card_h = 468.;
        let banner_h = 118.;

        // Seed hovered profile effect directly from the catalog so live hover preview is instant.
        if let Some(sku) = c.profile_effect_sku
            && let Some(fx) = self
                .local
                .catalog
                .effects
                .get(&sku)
                .filter(|fx| !fx.layers.is_empty())
        {
            let mut pe = self.profile_effects.borrow_mut();
            if pe.store.get(sku).is_none() {
                pe.store.insert_for(sku, fx.clone());
            }
        }

        let live_banner = (c.banner.is_some() || c.nameplate_picture.is_none())
            .then(|| self.live_banner_in(user.id, None, card_w, banner_h, cx))
            .flatten();
        let banner_img = if live_banner.is_some() {
            None
        } else {
            self.local_media(user.id, "banner")
                .map(|(_, i)| i)
                .or_else(|| self.profile_banner_image_in(user.id, None))
        };

        let (theme_top, theme_bot, theme_border, ring_fill, is_light) =
            if let Some([p, s]) = c.theme_colors {
                let pt = ProfileTheme::new((p, s), None, crate::ui::theme(), false);
                let (top, bot) = pt.card_gradient_stops();
                (
                    gpui::Hsla::from(top),
                    gpui::Hsla::from(bot),
                    gpui::Hsla::from(rgba((p << 8) | 0xb8)),
                    gpui::Hsla::from(top),
                    pt.light(),
                )
            } else {
                (
                    gpui::Hsla::from(rgba(0x1f212aff)),
                    gpui::Hsla::from(rgba(0x14151cff)),
                    gpui::Hsla::from(rgba(0xffffff1f)),
                    gpui::Hsla::from(rgba(0x1f212aff)),
                    false,
                )
            };
        let [accent_a, accent_b] = c.theme_colors.unwrap_or([0x5865f2, 0x2b2d42]);
        let primary_text: gpui::Hsla = if is_light {
            rgba(0x111214ff).into()
        } else {
            rgba(0xf2f3f5ff).into()
        };
        let muted_text: gpui::Hsla = if is_light {
            rgba(0x313338cc).into()
        } else {
            rgba(0xb5bac1ff).into()
        };
        let section_bg: gpui::Hsla = if is_light {
            rgba(0xffffff80).into()
        } else {
            rgba(0x0b0d145c).into()
        };
        let divider_col: gpui::Hsla = if is_light {
            rgba(0x00000018).into()
        } else {
            rgba(0xffffff16).into()
        };

        let eff_frame = c
            .profile_frame_sku
            .and_then(|id| self.frame_of_sku(&id.to_string()));
        let (back, front) = eff_frame
            .as_ref()
            .map(|f| self.frame_layers(f, card_w, Some(card_h), FrameSurface::Preview, 1000.))
            .or_else(|| {
                self.profile_frame_in(user.id, None).map(|f| {
                    self.frame_layers(&f, card_w, Some(card_h), FrameSurface::Preview, 1000.)
                })
            })
            .unwrap_or_default();

        let fx_sku = c
            .profile_effect_sku
            .or_else(|| self.profile_effect_sku_in(user.id, None));
        let fx = fx_sku.and_then(|sku| {
            self.profile_effect_layer(
                &if Some(target_id) == self.local.owner
                    && self.local.hover_preview == Some((Kind::Effect, sku))
                {
                    format!("studio-hover:{}", self.local.preview_epoch)
                } else {
                    "local-preview".to_owned()
                },
                sku,
                crate::ui::profile_effects::Surface::profile(card_w, false).without_intro_delay(),
                window,
                cx,
            )
        });

        let style = self.name_styles(&user, None);
        let status = if Some(target_id) == self.local.owner {
            self.stores.status.clone()
        } else {
            self.stores
                .presences
                .get(&target_id)
                .cloned()
                .unwrap_or_else(|| "online".to_owned())
        };
        let bio_text = self
            .fetched
            .get(&format!("profile:{}", user.id))
            .and_then(|body| {
                body["user_profile"]["bio"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or("Customizing my Gravecord profile look in real time.")
            .to_owned();
        let member_since = snowflake_member_since(user.id);

        let avatar_el = self.profile_avatar_with_decoration(
            &user,
            None,
            &status,
            Some(c.avatar_decoration.as_ref()),
            "studio-preview",
            cx,
        );
        let avatar_hotspot = if target_editable {
            div()
                .id("hero-hotspot-avatar")
                .relative()
                .cursor_pointer()
                .child(avatar_el)
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.local.tab = Some(Kind::Decoration);
                    this.local.banner_popover_open = false;
                    this.local.avatar_popover_open = false;
                    this.local.page = 0;
                    cx.notify();
                }))
                .into_any_element()
        } else {
            avatar_el.into_any_element()
        };

        let mut active_chips: Vec<&'static str> = Vec::new();
        if c.avatar_decoration.is_some() {
            active_chips.push("Deco");
        }
        if c.nameplate_picture.is_some() {
            active_chips.push("Plate");
        }
        if c.profile_effect_sku.is_some() {
            active_chips.push("Effect");
        }
        if c.profile_frame_sku.is_some() {
            active_chips.push("Frame");
        }

        let mut banner_zone = div()
            .relative()
            .flex_none()
            .w_full()
            .h(px(banner_h))
            .overflow_hidden()
            .bg(linear_gradient(
                135.,
                linear_color_stop(rgba((accent_a << 8) | 255), 0.),
                linear_color_stop(rgba((accent_b << 8) | 255), 1.),
            ))
            .children(if let Some(live) = live_banner {
                Some(live)
            } else {
                banner_img.map(|image| {
                    img(image)
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(gpui::ObjectFit::Cover)
                        .into_any_element()
                })
            })
            .child(div().absolute().inset_0().bg(linear_gradient(
                180.,
                linear_color_stop(rgba(0x00000000), 0.),
                linear_color_stop(rgba(0x00000044), 1.),
            )));
        if target_editable {
            banner_zone = banner_zone.child(
                div()
                    .id("hero-hotspot-banner")
                    .absolute()
                    .inset_0()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.local.banner_popover_open = !this.local.banner_popover_open;
                        this.local.avatar_popover_open = false;
                        this.local.reset_menu_open = false;
                        cx.notify();
                    })),
            );
        }

        let body_zone = div()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .px(px(16.))
            .pt(px(54.))
            .pb(px(14.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .id("hero-hotspot-name")
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .when(target_editable, |d| {
                        d.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.local.tab = Some(Kind::Nameplate);
                            this.local.banner_popover_open = false;
                            this.local.avatar_popover_open = false;
                            this.local.page = 0;
                            cx.notify();
                        }))
                    })
                    .child(
                        div()
                            .truncate()
                            .text_size(px(20.))
                            .font_weight(FontWeight(700.))
                            .text_color(primary_text)
                            .child(name_styles::name(
                                "local-display",
                                user.display_name().to_owned(),
                                style.as_ref(),
                                name_styles::Display::Animated,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .text_color(muted_text)
                                    .child(format!("@{}", user.username)),
                            )
                            .children(if active_chips.is_empty() {
                                vec![]
                            } else {
                                active_chips
                                    .into_iter()
                                    .map(|lbl| {
                                        div()
                                            .flex_none()
                                            .px(px(6.))
                                            .py(px(1.))
                                            .rounded_full()
                                            .bg(rgba(0x5865f238))
                                            .border_1()
                                            .border_color(rgba(0x5865f266))
                                            .text_size(px(10.))
                                            .font_weight(FontWeight(650.))
                                            .text_color(if is_light {
                                                rgba(0x1f2328ff)
                                            } else {
                                                rgba(0xd9ddffff)
                                            })
                                            .child(lbl)
                                    })
                                    .collect()
                            }),
                    ),
            )
            .child(div().w_full().h(px(1.)).bg(divider_col))
            .child(
                div()
                    .w_full()
                    .p(px(10.))
                    .rounded(px(10.))
                    .bg(section_bg)
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight(700.))
                                    .text_color(muted_text)
                                    .child("ABOUT ME"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .text_color(primary_text)
                                    .child(bio_text),
                            ),
                    )
                    .child(div().w_full().h(px(1.)).bg(divider_col))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight(700.))
                                    .text_color(muted_text)
                                    .child("MEMBER SINCE"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(primary_text)
                                    .child(member_since),
                            ),
                    ),
            )
            .child(div().flex_1())
            .child(
                div()
                    .w_full()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(8.))
                    .bg(rgba(0x5865f226))
                    .border_1()
                    .border_color(rgba(0x5865f24d))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight(650.))
                            .text_color(primary_text)
                            .child("Live Profile Preview"),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(muted_text)
                            .child("Hover any item to test"),
                    ),
            );

        let mut card = div()
            .id("studio-hero-card")
            .group("studio-hero-card")
            .relative()
            .flex_none()
            .w(px(card_w))
            .h(px(card_h))
            .rounded(px(16.))
            .border_1()
            .border_color(theme_border)
            .overflow_hidden()
            .bg(linear_gradient(
                180.,
                linear_color_stop(theme_top, 0.),
                linear_color_stop(theme_bot, 1.),
            ))
            .flex()
            .flex_col()
            .child(banner_zone)
            .child(body_zone)
            // Overlapping avatar zone with card-matched cutout ring.
            .child(
                div()
                    .absolute()
                    .left(px(14.))
                    .top(px(72.))
                    .size(px(92.))
                    .rounded_full()
                    .bg(ring_fill)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(avatar_hotspot),
            )
            // Full-height click-through Profile Effect & Profile Frame overlays.
            .children(fx);

        if target_editable {
            let popover_active =
                self.local.banner_popover_open || self.local.avatar_popover_open;
            let mut left_pills = div()
                .absolute()
                .top(px(8.))
                .left(px(8.))
                .flex()
                .items_center()
                .gap(px(4.));
            let mut right_pills = div()
                .absolute()
                .top(px(8.))
                .right(px(8.))
                .flex()
                .items_center()
                .gap(px(4.));
            if !popover_active {
                left_pills = left_pills
                    .opacity(0.42)
                    .group_hover("studio-hero-card", |s| s.opacity(1.0));
                right_pills = right_pills
                    .opacity(0.42)
                    .group_hover("studio-hero-card", |s| s.opacity(1.0));
            }
            card = card
                .child(
                    left_pills
                        .child(hero_pill(
                            "hero-pill-banner",
                            if self.local.banner_popover_open {
                                "Close Banner"
                            } else {
                                "Edit Banner"
                            },
                            |this, cx| {
                                this.local.banner_popover_open = !this.local.banner_popover_open;
                                this.local.avatar_popover_open = false;
                                this.local.reset_menu_open = false;
                                if this.local.banner_popover_open {
                                    let current_url = this
                                        .local_active_target()
                                        .and_then(|t| this.local_cosmetics_of_target(t))
                                        .and_then(|c| c.banner.clone())
                                        .filter(|u| is_safe_http_url(u))
                                        .unwrap_or_default();
                                    if let Some(f) =
                                        this.local.fields.get(FIELD_BANNER_URL).cloned()
                                    {
                                        f.update(cx, |e, _| e.set_text(&current_url));
                                    }
                                }
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(hero_pill(
                            "hero-pill-avatar",
                            if self.local.avatar_popover_open {
                                "Close Avatar"
                            } else {
                                "Edit Avatar"
                            },
                            |this, cx| {
                                this.local.avatar_popover_open = !this.local.avatar_popover_open;
                                this.local.banner_popover_open = false;
                                this.local.reset_menu_open = false;
                                if this.local.avatar_popover_open {
                                    let current_url = this
                                        .local_active_target()
                                        .and_then(|t| this.local_cosmetics_of_target(t))
                                        .and_then(|c| c.custom_avatar.clone())
                                        .filter(|u| is_safe_http_url(u))
                                        .unwrap_or_default();
                                    if let Some(f) =
                                        this.local.fields.get(FIELD_AVATAR_URL).cloned()
                                    {
                                        f.update(cx, |e, _| e.set_text(&current_url));
                                    }
                                }
                                cx.notify();
                            },
                            cx,
                        )),
                )
                .child(
                    right_pills
                        .child(hero_pill(
                            "hero-pill-effect",
                            "Effect",
                            |this, cx| {
                                this.local.tab = Some(Kind::Effect);
                                this.local.banner_popover_open = false;
                                this.local.avatar_popover_open = false;
                                this.local.page = 0;
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(hero_pill(
                            "hero-pill-frame",
                            "Frame",
                            |this, cx| {
                                this.local.tab = Some(Kind::Frame);
                                this.local.banner_popover_open = false;
                                this.local.avatar_popover_open = false;
                                this.local.page = 0;
                                cx.notify();
                            },
                            cx,
                        )),
                );
        }

        let scale = eff_frame.as_ref().map_or(0., |f| f.scale(card_w));
        let top = eff_frame.as_ref().map_or(0., |f| f.overflow_top * scale);
        let bottom = eff_frame.as_ref().map_or(0., |f| f.overflow_bottom * scale);
        div()
            .flex_none()
            .pt(px(top + 4.))
            .pb(px(bottom + 4.))
            .child(
                div()
                    .relative()
                    .w(px(card_w))
                    .h(px(card_h))
                    .children(back)
                    .child(card.child(preview_corners()))
                    .children(front),
            )
            .into_any_element()
    }

    fn render_nameplate_preview_strip(
        &mut self,
        target_id: Id,
        card_w: f32,
        target_editable: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let user = self.preview_user_for(target_id);
        let c = self.effective_preview_cosmetics(target_id);
        let style = self.name_styles(&user, None);
        let status = if Some(target_id) == self.local.owner {
            self.stores.status.clone()
        } else {
            self.stores
                .presences
                .get(&target_id)
                .cloned()
                .unwrap_or_else(|| "online".to_owned())
        };
        let animate = !crate::ui::motion::reduced()
            && crate::ui::memory_release::window_effectively_visible(window);
        let plate_sku: Option<Id> = c
            .nameplate_picture
            .as_deref()
            .and_then(|s| s.parse::<Id>().ok())
            .filter(|&id| id > 0);
        let palette_rgb = plate_sku
            .and_then(|sku_id| {
                Nameplate {
                    sku_id,
                    label: String::new(),
                    palette: c.nameplate_palette.clone().unwrap_or_default(),
                }
                .background(false)
            })
            .unwrap_or(0x1f2230);

        let mut art = None;
        if let Some(sku) = plate_sku {
            let motion = animate.then(|| catalog::art(sku, true));
            let still = catalog::art(sku, false);
            for url in [motion, Some(still)].into_iter().flatten() {
                let key = format!("local-preview:{url}");
                if let Some(image) = self.images.get(&key).cloned() {
                    if animate && assets::animated(image.bytes()) {
                        art = Some((sku, key, image));
                        break;
                    }
                    if art.is_none() {
                        art = Some((sku, key, image));
                    }
                    continue;
                }
                self.request_image(key, url);
            }
        }

        let strip_h = 56.;
        let scale = window.scale_factor().max(1.);
        let mut strip = div()
            .id("studio-nameplate-strip")
            .relative()
            .flex_none()
            .w(px(card_w))
            .h(px(strip_h))
            .rounded(px(10.))
            .overflow_hidden()
            .border_1()
            .border_color(if plate_sku.is_some() {
                rgba((palette_rgb << 8) | 0x88)
            } else {
                rgba(0xffffff1a)
            })
            .bg(linear_gradient(
                90.,
                linear_color_stop(rgba(0x181a22ff), 0.),
                linear_color_stop(rgba((palette_rgb << 8) | 0xaa), 1.),
            ))
            .when(target_editable, |d| {
                d.cursor_pointer()
                    .hover(|s| s.border_color(rgba(0x5865f2cc)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.local.tab = Some(Kind::Nameplate);
                        this.local.banner_popover_open = false;
                        this.local.avatar_popover_open = false;
                        this.local.page = 0;
                        cx.notify();
                    }))
            });

        if let Some((sku, key, image)) = art {
            strip = strip.child(if animate && assets::animated(image.bytes()) {
                let tile_key = format!("local-tile:nameplate:preview:{sku}:{key}");
                self.media_tile(
                    &tile_key,
                    image,
                    crate::ui::gif_tiles::TileLook {
                        pixels: (
                            (card_w * scale).round() as u32,
                            (strip_h * scale).round() as u32,
                        ),
                        radius: 10.,
                        cover: true,
                        post: None,
                        wanted: true,
                    },
                    cx,
                )
            } else {
                img(image)
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(gpui::ObjectFit::Cover)
                    .into_any_element()
            });
        }

        // Smooth left-to-right readability scrim matching Discord member-row nameplates.
        strip = strip.child(div().absolute().inset_0().bg(linear_gradient(
            90.,
            linear_color_stop(rgba(0x111218dc), 0.),
            linear_color_stop(rgba(0x11121818), 0.72),
        )));

        strip
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .relative()
                                    .flex_none()
                                    .size(px(34.))
                                    .child(self.render_mini_avatar(target_id, 34.))
                                    .child(
                                        div()
                                            .absolute()
                                            .bottom(px(-1.))
                                            .right(px(-1.))
                                            .size(px(12.))
                                            .rounded_full()
                                            .bg(rgba(status_dot_color(&status)))
                                            .border_2()
                                            .border_color(rgba(0x14151cff)),
                                    ),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(14.))
                                            .font_weight(FontWeight(700.))
                                            .text_color(rgba(0xffffffff))
                                            .child(name_styles::name(
                                                "local-plate-preview-name",
                                                user.display_name().to_owned(),
                                                style.as_ref(),
                                                name_styles::Display::Animated,
                                            )),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(10.))
                                            .text_color(rgba(0xffffffc2))
                                            .child(if plate_sku.is_some() {
                                                "Member Row Nameplate"
                                            } else {
                                                "No Nameplate Equipped"
                                            }),
                                    ),
                            ),
                    )
                    .when(target_editable, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .px(px(7.))
                                .py(px(3.))
                                .rounded_full()
                                .bg(rgba(0x0b0d14b8))
                                .border_1()
                                .border_color(rgba(0xffffff26))
                                .text_size(px(10.))
                                .font_weight(FontWeight(650.))
                                .text_color(rgba(0xffffffff))
                                .child("Change"),
                        )
                    }),
            )
            .into_any_element()
    }

    fn quick_banner_popover(
        &self,
        target_id: Id,
        banner_editor: Entity<Editor>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_banner = self
            .local_cosmetics_of_target(target_id)
            .is_some_and(|c| c.banner.is_some());
        let is_local_file = self
            .local_cosmetics_of_target(target_id)
            .and_then(|c| c.banner.as_deref())
            .is_some_and(|b| {
                b.trim()
                    .get(..5)
                    .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
            });
        let media_badge: Option<(String, bool)> = if let Some(ref st) = self.local.banner_url_status
        {
            Some(st.clone())
        } else if let Some(MediaHydration::Ready {
            animated,
            bytes_len,
        }) = self.local.media_status.get(&(target_id, "banner"))
        {
            let mib = *bytes_len as f64 / (1024.0 * 1024.0);
            let size_str = if mib >= 0.95 {
                format!("{mib:.1} MiB")
            } else {
                format!("{} KiB", (*bytes_len / 1024).max(1))
            };
            let kind_lbl = if *animated { "Animated" } else { "Static" };
            let share_lbl = if is_local_file {
                "Auto-shared on publish"
            } else {
                "Shareable"
            };
            Some((
                format!("{kind_lbl} banner · {size_str} · {share_lbl}"),
                true,
            ))
        } else if let Some(MediaHydration::Failed { reason, .. }) =
            self.local.media_status.get(&(target_id, "banner"))
        {
            Some((reason.clone(), false))
        } else {
            None
        };

        let checking = self.local.banner_url_checking;
        let apply_editor = banner_editor.clone();
        let paste_editor = banner_editor.clone();

        card_box()
            .bg(color("--background-surface-higher"))
            .border_color(rgba(0x5865f266))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        row()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight(700.))
                                    .text_color(color("--text-strong"))
                                    .child("Quick Banner"),
                            )
                            .when_some(media_badge, |r, (msg, ok)| {
                                r.child(if ok {
                                    chip(msg, 0x24804638, 0x77e89bff)
                                } else {
                                    chip(msg, 0xda373c38, 0xff9a9dff)
                                })
                            }),
                    )
                    .child(button(
                        "close-banner-popover",
                        "×",
                        false,
                        |this, cx| {
                            this.local.banner_popover_open = false;
                            cx.notify();
                        },
                        cx,
                    )),
            )
            .child(
                row()
                    .child(pill_button(
                        "banner-upload-pc",
                        "Upload GIF / Image from PC",
                        true,
                        false,
                        |this, cx| this.pick_local_banner_file(cx),
                        cx,
                    ))
                    .when(has_banner, |r| {
                        r.child(danger_button(
                            "banner-remove",
                            "Remove Banner",
                            |this, cx| this.clear_local_banner(cx),
                            cx,
                        ))
                    }),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .font_weight(FontWeight(650.))
                    .text_color(color("--text-muted"))
                    .child("Or paste a direct HTTPS image / GIF link"),
            )
            .child(
                row()
                    .child(field(banner_editor))
                    .child(pill_button(
                        "banner-url-apply",
                        if checking { "Checking…" } else { "Apply Link" },
                        false,
                        checking,
                        move |this, cx| {
                            let raw = apply_editor.read(cx).text().to_owned();
                            this.apply_local_banner_url(raw, cx);
                        },
                        cx,
                    ))
                    .child(button(
                        "banner-url-paste",
                        "Paste",
                        false,
                        move |this, cx| {
                            let Some(raw) = cx.read_from_clipboard().and_then(|c| c.text()) else {
                                this.local.banner_url_status =
                                    Some(("Clipboard has no text.".to_owned(), false));
                                cx.notify();
                                return;
                            };
                            let trimmed = raw.trim().to_owned();
                            paste_editor.update(cx, |e, _| e.set_text(&trimmed));
                            this.apply_local_banner_url(trimmed, cx);
                        },
                        cx,
                    )),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(color("--text-muted"))
                    .child("GIF, WebP, PNG, or JPEG up to 8 MiB. Files uploaded from your PC are attached automatically when you click Share Look to Server."),
            )
            .into_any_element()
    }

    fn quick_avatar_popover(
        &self,
        target_id: Id,
        avatar_editor: Entity<Editor>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_avatar = self
            .local_cosmetics_of_target(target_id)
            .is_some_and(|c| c.custom_avatar.is_some());
        let is_local_file = self
            .local_cosmetics_of_target(target_id)
            .and_then(|c| c.custom_avatar.as_deref())
            .is_some_and(|b| {
                b.trim()
                    .get(..5)
                    .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
            });
        let media_badge: Option<(String, bool)> = if let Some(ref st) = self.local.avatar_url_status
        {
            Some(st.clone())
        } else if let Some(MediaHydration::Ready {
            animated,
            bytes_len,
        }) = self.local.media_status.get(&(target_id, "avatar"))
        {
            let mib = *bytes_len as f64 / (1024.0 * 1024.0);
            let size_str = if mib >= 0.95 {
                format!("{mib:.1} MiB")
            } else {
                format!("{} KiB", (*bytes_len / 1024).max(1))
            };
            let kind_lbl = if *animated { "Animated" } else { "Static" };
            let share_lbl = if is_local_file {
                "Auto-shared on publish"
            } else {
                "Shareable"
            };
            Some((
                format!("{kind_lbl} avatar · {size_str} · {share_lbl}"),
                true,
            ))
        } else if let Some(MediaHydration::Failed { reason, .. }) =
            self.local.media_status.get(&(target_id, "avatar"))
        {
            Some((reason.clone(), false))
        } else {
            None
        };

        let checking = self.local.avatar_url_checking;
        let apply_editor = avatar_editor.clone();
        let paste_editor = avatar_editor.clone();

        card_box()
            .bg(color("--background-surface-higher"))
            .border_color(rgba(0x5865f266))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        row()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight(700.))
                                    .text_color(color("--text-strong"))
                                    .child("Quick Avatar"),
                            )
                            .when_some(media_badge, |r, (msg, ok)| {
                                r.child(if ok {
                                    chip(msg, 0x24804638, 0x77e89bff)
                                } else {
                                    chip(msg, 0xda373c38, 0xff9a9dff)
                                })
                            }),
                    )
                    .child(button(
                        "close-avatar-popover",
                        "×",
                        false,
                        |this, cx| {
                            this.local.avatar_popover_open = false;
                            cx.notify();
                        },
                        cx,
                    )),
            )
            .child(
                row()
                    .child(pill_button(
                        "avatar-upload-pc",
                        "Upload GIF / Image from PC",
                        true,
                        false,
                        |this, cx| this.pick_local_avatar_file(cx),
                        cx,
                    ))
                    .when(has_avatar, |r| {
                        r.child(danger_button(
                            "avatar-remove",
                            "Remove Avatar",
                            |this, cx| this.clear_local_avatar(cx),
                            cx,
                        ))
                    }),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .font_weight(FontWeight(650.))
                    .text_color(color("--text-muted"))
                    .child("Or paste a direct HTTPS image / GIF link"),
            )
            .child(
                row()
                    .child(field(avatar_editor))
                    .child(pill_button(
                        "avatar-url-apply",
                        if checking { "Checking…" } else { "Apply Link" },
                        false,
                        checking,
                        move |this, cx| {
                            let raw = apply_editor.read(cx).text().to_owned();
                            this.apply_local_avatar_url(raw, cx);
                        },
                        cx,
                    ))
                    .child(button(
                        "avatar-url-paste",
                        "Paste",
                        false,
                        move |this, cx| {
                            let Some(raw) = cx.read_from_clipboard().and_then(|c| c.text()) else {
                                this.local.avatar_url_status =
                                    Some(("Clipboard has no text.".to_owned(), false));
                                cx.notify();
                                return;
                            };
                            let trimmed = raw.trim().to_owned();
                            paste_editor.update(cx, |e, _| e.set_text(&trimmed));
                            this.apply_local_avatar_url(trimmed, cx);
                        },
                        cx,
                    )),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(color("--text-muted"))
                    .child("GIF, WebP, PNG, or JPEG up to 8 MiB. Files uploaded from your PC are attached automatically when you click Share Look to Server."),
            )
            .into_any_element()
    }

    fn render_studio_left_column(
        &mut self,
        target_id: Id,
        owner: Id,
        card_w: f32,
        fields: &[Entity<Editor>],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_self = target_id == owner;
        let target_editable = self.local_target_editable(target_id);
        let kind = self.local.tab.unwrap_or(Kind::Decoration);

        let mut col = div()
            .w(px(card_w))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.));

        col = col.child(self.render_vertical_profile_preview(
            target_id,
            card_w,
            target_editable,
            window,
            cx,
        ));
        col = col.child(self.render_nameplate_preview_strip(
            target_id,
            card_w,
            target_editable,
            window,
            cx,
        ));

        if self.local.banner_popover_open && target_editable {
            col = col.child(div().w_full().child(self.quick_banner_popover(
                target_id,
                fields[FIELD_BANNER_URL].clone(),
                cx,
            )));
        }

        if self.local.avatar_popover_open && target_editable {
            col = col.child(div().w_full().child(self.quick_avatar_popover(
                target_id,
                fields[FIELD_AVATAR_URL].clone(),
                cx,
            )));
        }

        // Primary Action Bar (compact under vertical preview).
        let active_guild_sync = self.guild.and_then(|gid| {
            self.local.sync.primary_channel_for_guild(gid).map(|cfg| {
                let ch_name = self
                    .channel_name_in_guild(gid, cfg.channel_id)
                    .unwrap_or_else(|| "channel".to_owned());
                (gid, cfg.channel_id, ch_name, cfg.my_last_post_id.is_some())
            })
        });
        let can_undo = is_self && !self.local.undo_stack.is_empty();
        let reset_open = self.local.reset_menu_open;
        let share_btn_label = if let Some((_, _, ref ch_name, has_post)) = active_guild_sync {
            if has_post {
                format!("Update Look → #{ch_name}")
            } else {
                format!("Share Look → #{ch_name}")
            }
        } else {
            "Share Look to Server".to_owned()
        };
        let active_guild_id_ch = active_guild_sync
            .as_ref()
            .map(|(gid, cid, _, has_post)| (*gid, *cid, *has_post));

        if is_self {
            let mut primary_row = div().w_full().flex().items_center().gap(px(6.));
            if self.local.returning.is_some() {
                primary_row = primary_row.child(button(
                    "return-main",
                    "← Profile",
                    false,
                    |this, cx| {
                        this.profile_editor = this.local.returning.take();
                        this.close_settings(cx);
                    },
                    cx,
                ));
            }
            primary_row = primary_row.child(
                div().flex_1().min_w_0().child(
                    div()
                        .id("studio-share-cta")
                        .w_full()
                        .cursor_pointer()
                        .rounded(px(8.))
                        .px(px(12.))
                        .py(px(8.))
                        .bg(rgba(0x5865f2ff))
                        .hover(|s| s.bg(rgba(0x4752c4ff)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.))
                        .font_weight(FontWeight(700.))
                        .text_color(rgba(0xffffffff))
                        .child(div().truncate().child(share_btn_label))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !sharing_enabled() {
                                this.local.section = StudioSection::FriendsSync;
                                cx.notify();
                                return;
                            }
                            if let Some((gid, cid, _)) = active_guild_id_ch {
                                this.publish_to_sync_channel(gid, cid, cx);
                            } else {
                                this.local.section = StudioSection::FriendsSync;
                                this.local.channel_picker_open = true;
                                this.show_success_toast(
                                    "Pick a channel on this server to share your look!".to_owned(),
                                    cx,
                                );
                                cx.notify();
                            }
                        })),
                ),
            );
            col = col.child(primary_row);
        }

        if target_editable {
            let mut actions = div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.));
            if is_self {
                actions = actions.child(
                    uniform_action_button(
                        "studio-save-outfit",
                        "Save Outfit",
                        false,
                        false,
                        |this, cx| {
                            this.local.section = StudioSection::Outfits;
                            cx.notify();
                        },
                        cx,
                    )
                    .flex_grow(1.0)
                    .min_w(px(78.)),
                );
            }
            actions = actions
                .child(
                    uniform_action_button(
                        "studio-shuffle",
                        "Shuffle",
                        false,
                        false,
                        move |this, cx| this.shuffle_local_tab(kind, cx),
                        cx,
                    )
                    .flex_1()
                    .min_w_0(),
                )
                .when(is_self, |r| {
                    r.child(
                        uniform_action_button(
                            "studio-undo",
                            "Undo",
                            false,
                            !can_undo,
                            |this, cx| this.undo_local_cosmetics(cx),
                            cx,
                        )
                        .flex_1()
                        .min_w_0(),
                    )
                })
                .child(
                    uniform_action_button(
                        "studio-reset-menu",
                        if reset_open { "Reset ▲" } else { "Reset ▾" },
                        reset_open,
                        false,
                        |this, cx| {
                            this.local.reset_menu_open = !this.local.reset_menu_open;
                            cx.notify();
                        },
                        cx,
                    )
                    .flex_1()
                    .min_w_0(),
                );
            col = col.child(actions);
        }

        if reset_open && target_editable {
            let slot_name = match kind {
                Kind::Decoration => "Avatar",
                Kind::Nameplate => "Nameplate",
                Kind::Effect => "Effect",
                Kind::Frame => "Frame",
            };
            let slot_label = match kind {
                Kind::Decoration => "Avatar Deco",
                Kind::Nameplate => "Nameplate",
                Kind::Effect => "Effect",
                Kind::Frame => "Frame",
            };
            col = col.child(
                div().w_full().child(
                    card_box().bg(color("--background-surface-higher")).child(
                        row()
                            .child(button(
                                "reset-current-slot",
                                format!("Reset {slot_label}"),
                                false,
                                move |this, cx| this.local_clear(slot_name, cx),
                                cx,
                            ))
                            .child(danger_button(
                                "reset-all-slots",
                                "Reset All",
                                |this, cx| this.local_clear("All", cx),
                                cx,
                            ))
                            .child(button(
                                "reset-cancel",
                                "Cancel",
                                false,
                                |this, cx| {
                                    this.local.reset_menu_open = false;
                                    cx.notify();
                                },
                                cx,
                            )),
                    ),
                ),
            );
        }

        if is_self && sharing_enabled() {
            col = col.child(self.publish_feedback(cx));
        }
        let catalog_failed = self.local.catalog_failures.values().any(|&v| v > 2);
        let pinned_failed = self.profile_effects.borrow().pinned_failed();
        // A failed candidate is not a failed preview. The grid reports exhausted chains.
        let tile_failed = self
            .gif_tiles
            .borrow()
            .failed_count_with_prefix("pe-stream:studio-hover:");
        if catalog_failed || pinned_failed || tile_failed > 0 {
            let detail = if tile_failed > 0 {
                "This effect could not be decoded."
            } else if pinned_failed {
                "Some profile artwork is unavailable."
            } else {
                "Some catalog details could not be loaded."
            };
            col = col.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(color("--text-muted"))
                            .child(detail),
                    )
                    .child(button(
                        "studio-art-retry",
                        "Retry missing artwork",
                        false,
                        |this, cx| this.retry_studio_art(cx),
                        cx,
                    )),
            );
        }
        if !self.local.status.is_empty() {
            col = col.child(
                div()
                    .w_full()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(7.))
                    .bg(color("--background-base-lower"))
                    .text_size(px(12.))
                    .text_color(color("--text-strong"))
                    .child(self.local.status.clone()),
            );
        }

        col.into_any_element()
    }

    fn render_studio_catalog_column(
        &mut self,
        target_id: Id,
        catalog_w: f32,
        target_editable: bool,
        fields: &[Entity<Editor>],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let kind = self.local.tab.unwrap_or(Kind::Decoration);
        let query = fields[FIELD_SEARCH].read(cx).text().trim().to_lowercase();
        let active_filter = self.local.catalog_filter;

        let mut col = div().w_full().flex().flex_col().gap(px(10.));

        if !target_editable {
            col = col.child(
                card_box().child(
                    div()
                        .text_size(px(12.))
                        .text_color(color("--text-muted"))
                        .child("This friend shared their look as view-only. You can preview it beside this card, hide it, or switch back to your own look."),
                ),
            );
            return col.into_any_element();
        }

        // Single-row Segmented Category Tabs (`Avatar Deco` | `Nameplates` | `Effects` | `Frames`).
        let mut tabs = div()
            .flex()
            .w_full()
            .gap(px(3.))
            .rounded(px(9.))
            .bg(color("--background-base-lower"))
            .p(px(3.));
        for (tab, label) in TABS {
            let count = self.local.catalog.count(tab);
            let active = tab == kind;
            tabs = tabs.child(
                div()
                    .id(SharedString::from(format!("studio-cat-{label}")))
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(5.))
                    .py(px(7.))
                    .px(px(4.))
                    .cursor_pointer()
                    .rounded(px(7.))
                    .bg(if active {
                        rgba(0x5865f2ff)
                    } else {
                        rgba(0x00000000)
                    })
                    .hover(|s| {
                        s.bg(if active {
                            rgba(0x5865f2ff)
                        } else {
                            rgba(0xffffff12)
                        })
                    })
                    .text_size(px(if catalog_w < 420. { 11. } else { 12. }))
                    .font_weight(FontWeight(if active { 700. } else { 550. }))
                    .text_color(if active {
                        rgba(0xffffffff).into()
                    } else {
                        color("--text-default")
                    })
                    .child(div().truncate().child(label))
                    .when(catalog_w >= 400., |d| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(if active {
                                    rgba(0xffffffcc).into()
                                } else {
                                    color("--text-subtle")
                                })
                                .child(count.to_string()),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_studio_hover(None, cx);
                        this.local.tab = Some(tab);
                        this.local.page = 0;
                        cx.notify();
                    })),
            );
        }
        col = col.child(tabs);

        let c = self
            .local_cosmetics_of_target(target_id)
            .cloned()
            .unwrap_or_default();
        let selected = match kind {
            Kind::Effect => c.profile_effect_sku,
            Kind::Frame => c.profile_frame_sku,
            Kind::Decoration => c.avatar_decoration.as_ref().map(|d| d.sku_id),
            Kind::Nameplate => c.nameplate_picture.as_ref().and_then(|s| s.parse().ok()),
        };

        // Unified Search Bar + 1-click Filter Pills.
        let search_editor = fields[FIELD_SEARCH].clone();
        let search_clear_editor = fields[FIELD_SEARCH].clone();
        let search_bar = row()
            .child(field(search_editor))
            .when(!query.is_empty(), |r| {
                r.child(button(
                    "search-clear",
                    "Clear",
                    false,
                    move |this, cx| {
                        search_clear_editor.update(cx, |e, _| e.set_text(""));
                        this.local.page = 0;
                        cx.notify();
                    },
                    cx,
                ))
            });
        col = col.child(search_bar);

        let filter_row = row()
            .child(button(
                "filter-all",
                "All",
                active_filter == CatalogFilter::All,
                |this, cx| {
                    this.local.catalog_filter = CatalogFilter::All;
                    this.local.filter_favorites = false;
                    this.local.page = 0;
                    cx.notify();
                },
                cx,
            ))
            .child(button(
                "filter-favorites",
                "★ Favorites",
                active_filter == CatalogFilter::Favorites,
                |this, cx| {
                    this.local.catalog_filter = CatalogFilter::Favorites;
                    this.local.filter_favorites = true;
                    this.local.page = 0;
                    cx.notify();
                },
                cx,
            ))
            .child(button(
                "filter-recent",
                "Recent",
                active_filter == CatalogFilter::Recent,
                |this, cx| {
                    this.local.catalog_filter = CatalogFilter::Recent;
                    this.local.filter_favorites = false;
                    this.local.page = 0;
                    cx.notify();
                },
                cx,
            ))
            .child(button(
                "filter-equipped",
                "Equipped",
                active_filter == CatalogFilter::Equipped,
                |this, cx| {
                    this.local.catalog_filter = CatalogFilter::Equipped;
                    this.local.filter_favorites = false;
                    this.local.page = 0;
                    cx.notify();
                },
                cx,
            ))
            .when_some(selected, |r, eq_sku| {
                r.child(button(
                    "jump-equipped",
                    "Jump to Equipped",
                    false,
                    move |this, cx| {
                        this.local.catalog_filter = CatalogFilter::All;
                        this.local.filter_favorites = false;
                        this.local.fields[FIELD_SEARCH].update(cx, |e, _| e.set_text(""));
                        this.local.catalog.prepare_matching(kind, "");
                        if let Some(pos) = this
                            .local
                            .catalog
                            .cached_matching()
                            .filter(|card| card.sku == eq_sku || !this.is_broken_observed_card(card, true))
                            .position(|card| card.sku == eq_sku)
                        {
                            this.local.page = pos / PAGE;
                        }
                        cx.notify();
                    },
                    cx,
                ))
            });
        col = col.child(filter_row);

        let animate = !crate::ui::motion::reduced()
            && crate::ui::memory_release::window_effectively_visible(window);
        // Keep only indices for the last query. Clone card payloads only for the visible page.
        match active_filter {
            CatalogFilter::Equipped => self.local.catalog.prepare_matching(kind, ""),
            CatalogFilter::All | CatalogFilter::Favorites => {
                self.local.catalog.prepare_matching(kind, &query);
            }
            CatalogFilter::Recent => {}
        }
        let filtered: Vec<&catalog::Card> = match active_filter {
            CatalogFilter::Recent => self
                .local
                .qol
                .recents
                .iter()
                .filter_map(|k| {
                    let (ty, sku) = k.split_once(':')?;
                    if ty.parse::<i64>().ok()? != kind.item_kind() {
                        return None;
                    }
                    self.local.catalog.get(kind, sku.parse().ok()?)
                })
                .filter(|card| {
                    (query.is_empty()
                        || card.label.to_lowercase().contains(&query)
                        || card.display_label().to_lowercase().contains(&query)
                        || card.sku.to_string().contains(&query))
                        && (selected == Some(card.sku)
                            || !self.is_broken_observed_card(card, animate))
                })
                .collect(),
            CatalogFilter::Equipped => self
                .local
                .catalog
                .cached_matching()
                .filter(|card| selected == Some(card.sku))
                .collect(),
            CatalogFilter::All | CatalogFilter::Favorites => self
                .local
                .catalog
                .cached_matching()
                .filter(|card| {
                    (active_filter == CatalogFilter::All
                        || self.local.qol.is_favorite(kind.item_kind(), card.sku))
                        && (selected == Some(card.sku)
                            || !self.is_broken_observed_card(card, animate))
                })
                .collect(),
        };
        let total = filtered.len();
        let pages = total.div_ceil(PAGE).max(1);
        let index = self.local.page.min(pages - 1);
        let cards: Vec<_> = filtered
            .into_iter()
            .skip(index * PAGE)
            .take(PAGE)
            .cloned()
            .collect();

        if pages > 1 {
            col = col.child(
                row()
                    .justify_between()
                    .child(button(
                        "prev-page",
                        "← Prev",
                        false,
                        move |this, cx| {
                            this.local.page = index.saturating_sub(1);
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(600.))
                            .text_color(color("--text-muted"))
                            .child(format!("Page {} of {pages} ({total} items)", index + 1)),
                    )
                    .child(button(
                        "next-page",
                        "Next →",
                        false,
                        move |this, cx| {
                            this.local.page = (index + 1).min(pages - 1);
                            cx.notify();
                        },
                        cx,
                    )),
            );
        }

        let layout = catalog_grid_layout(kind, catalog_w);
        let scale = window.scale_factor().max(1.);
        let mut grid = row().gap(px(8.));
        let target_user = self.preview_user_for(target_id);
        let display_name_str = target_user.display_name().to_owned();
        let status = if Some(target_id) == self.local.owner {
            self.stores.status.clone()
        } else {
            self.stores
                .presences
                .get(&target_id)
                .cloned()
                .unwrap_or_else(|| "online".to_owned())
        };
        let avatar = {
            let (key, _) = self.guild_avatar_source_in(&target_user, None);
            self.images.get(&key).cloned()
        };

        // Convenient 1-click "None" card on first page of `All`.
        if active_filter == CatalogFilter::All && index == 0 && query.is_empty() {
            let slot_name = match kind {
                Kind::Decoration => "Avatar",
                Kind::Nameplate => "Nameplate",
                Kind::Effect => "Effect",
                Kind::Frame => "Frame",
            };
            let is_none = selected.is_none();
            grid = grid.child(
                div()
                    .id("local-card-none")
                    .w(px(layout.tile_w))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .p(px(6.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(if is_none {
                        rgba(0x5865f2ff).into()
                    } else {
                        color("--border-subtle")
                    })
                    .bg(color("--background-base-lower"))
                    .cursor_pointer()
                    .hover(|s| s.bg(color("--interactive-background-hover")))
                    .on_click(cx.listener(move |this, _, _, cx| this.local_clear(slot_name, cx)))
                    .child(
                        div()
                            .w_full()
                            .h(px(layout.visual_h))
                            .rounded(px(8.))
                            .bg(color("--background-surface-higher"))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(18.))
                            .text_color(color("--text-muted"))
                            .child("∅"),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(FontWeight(600.))
                            .text_color(color("--text-default"))
                            .child("None / Default"),
                    ),
            );
        }

        let mut missing = 0usize;
        for card in cards {
            let id = card.sku;
            let is_fav = self.local.qol.is_favorite(kind.item_kind(), id);
            let is_equipped = selected == Some(id);
            let mut item = div()
                .id(SharedString::from(format!("local-card-{id}")))
                .relative()
                .w(px(layout.tile_w))
                .flex()
                .flex_col()
                .gap(px(6.))
                .p(px(6.))
                .rounded(px(10.))
                .overflow_hidden()
                .border_1()
                .border_color(if is_equipped {
                    rgba(0x5865f2ff).into()
                } else {
                    color("--border-subtle")
                })
                .bg(color("--background-base-lower"))
                .cursor_pointer()
                .hover(|s| {
                    s.bg(color("--interactive-background-hover"))
                        .border_color(if is_equipped {
                            rgba(0x5865f2ff)
                        } else {
                            rgba(0x5865f288)
                        })
                })
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    let next = studio_hover(this.local.hover_preview, (kind, id), *hovered);
                    this.set_studio_hover(next, cx);
                }))
                .on_click(cx.listener(move |this, _, _, cx| this.local_equip(kind, id, cx)));

            let visual_w = layout.visual_w;
            let visual_h = layout.visual_h;
            let dpi_w = (visual_w * scale).round().max(1.) as u32;
            let dpi_h = (visual_h * scale).round().max(1.) as u32;

            let visual = match kind {
                Kind::Nameplate => {
                    let palette_rgb = Nameplate {
                        sku_id: id,
                        label: String::new(),
                        palette: card.palette.clone().unwrap_or_default(),
                    }
                    .background(false)
                    .unwrap_or(0x1f2230);

                    let mut art = None;
                    let mut pending = false;
                    for url in [
                        animate.then(|| catalog::art(id, true)),
                        Some(card.picture.clone()),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if !url.starts_with("https://cdn.discordapp.com/")
                            && !url.starts_with("https://media.discordapp.net/")
                        {
                            continue;
                        }
                        let key = format!("local-preview:{url}");
                        self.local.pins.insert(key.clone());
                        if let Some(image) = self.images.get(&key).cloned() {
                            if animate && assets::animated(image.bytes()) {
                                art = Some((key, image));
                                break;
                            }
                            if art.is_none() {
                                art = Some((key, image));
                            }
                            continue;
                        }
                        pending |= !self.image_has_failed(&key);
                        self.request_image(key, url);
                    }
                    missing += usize::from(preview_missing(art.is_some(), pending));

                    let mut strip = div()
                        .w_full()
                        .relative()
                        .h(px(visual_h))
                        .rounded(px(8.))
                        .overflow_hidden()
                        .bg(linear_gradient(
                            90.,
                            linear_color_stop(rgba(0x181a22ff), 0.),
                            linear_color_stop(rgba((palette_rgb << 8) | 0xb0), 1.),
                        ));
                    if let Some((key, image)) = art {
                        strip = strip.child(if animate && assets::animated(image.bytes()) {
                            let tile_key = format!("local-tile:nameplate:{id}:{key}");
                            self.media_tile(
                                &tile_key,
                                image,
                                crate::ui::gif_tiles::TileLook {
                                    pixels: (dpi_w, dpi_h),
                                    radius: 8.,
                                    cover: true,
                                    post: None,
                                    wanted: true,
                                },
                                cx,
                            )
                        } else {
                            img(image)
                                .absolute()
                                .inset_0()
                                .size_full()
                                .object_fit(gpui::ObjectFit::Cover)
                                .into_any_element()
                        });
                    }
                    // Member-row readability scrim + mini avatar + username placeholder.
                    strip
                        .child(div().absolute().inset_0().bg(linear_gradient(
                            90.,
                            linear_color_stop(rgba(0x101218d6), 0.),
                            linear_color_stop(rgba(0x10121800), 0.72),
                        )))
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .px(px(10.))
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .relative()
                                        .flex_none()
                                        .size(px(28.))
                                        .child(self.render_mini_avatar(target_id, 28.))
                                        .child(
                                            div()
                                                .absolute()
                                                .bottom(px(-1.))
                                                .right(px(-1.))
                                                .size(px(10.))
                                                .rounded_full()
                                                .bg(rgba(status_dot_color(&status)))
                                                .border_2()
                                                .border_color(rgba(0x14151cff)),
                                        ),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight(650.))
                                        .text_color(rgba(0xffffffee))
                                        .child(display_name_str.clone()),
                                ),
                        )
                }
                Kind::Decoration => {
                    let mut box_el = div()
                        .w_full()
                        .relative()
                        .h(px(visual_h))
                        .rounded(px(8.))
                        .overflow_hidden()
                        .bg(color("--background-surface-higher"))
                        .flex()
                        .justify_center()
                        .items_center();
                    if let Some(base) = avatar.clone() {
                        box_el = box_el.child(
                            img(base)
                                .size(px(visual_h * 0.72))
                                .rounded_full()
                                .object_fit(gpui::ObjectFit::Cover),
                        );
                    }
                    let mut art = None;
                    let motion = animate.then(|| catalog::art(id, true));
                    let preset = card
                        .asset
                        .as_deref()
                        .filter(|a| {
                            !a.is_empty()
                                && a.bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                        })
                        .map(|a| {
                            format!(
                                "https://cdn.discordapp.com/avatar-decoration-presets/{a}.png?size=160&passthrough={animate}"
                            )
                        });
                    let mut pending = false;
                    for url in [motion, preset, Some(card.picture.clone())]
                        .into_iter()
                        .flatten()
                    {
                        if !url.starts_with("https://cdn.discordapp.com/")
                            && !url.starts_with("https://media.discordapp.net/")
                        {
                            continue;
                        }
                        let key = format!("local-preview:{url}");
                        self.local.pins.insert(key.clone());
                        if let Some(image) = self.images.get(&key).cloned() {
                            if animate && assets::animated(image.bytes()) {
                                art = Some((key, image));
                                break;
                            }
                            if art.is_none() {
                                art = Some((key, image));
                            }
                            continue;
                        }
                        pending |= !self.image_has_failed(&key);
                        self.request_image(key, url);
                    }
                    missing += usize::from(preview_missing(art.is_some(), pending));
                    if let Some((key, image)) = art {
                        box_el = box_el.child(if animate && assets::animated(image.bytes()) {
                            let tile_key = format!("local-tile:deco:{id}:{key}");
                            self.media_tile(
                                &tile_key,
                                image,
                                crate::ui::gif_tiles::TileLook {
                                    pixels: (dpi_w, dpi_h),
                                    radius: 8.,
                                    cover: false,
                                    post: None,
                                    wanted: true,
                                },
                                cx,
                            )
                        } else {
                            img(image)
                                .absolute()
                                .inset_0()
                                .size_full()
                                .object_fit(gpui::ObjectFit::Contain)
                                .into_any_element()
                        });
                    }
                    box_el
                }
                Kind::Effect => {
                    let (visual_w, visual_h) = effect_rect(visual_w, visual_h);
                    let mut box_el = div()
                        .w(px(visual_w))
                        .relative()
                        .h(px(visual_h))
                        .rounded(px(8.))
                        .overflow_hidden()
                        .bg(linear_gradient(
                            180.,
                            linear_color_stop(rgba(0x232634ff), 0.),
                            linear_color_stop(rgba(0x13141cff), 1.),
                        ))
                        // Subtle mini profile silhouette so transparent effects read clearly.
                        .child(div().w_full().h(px(visual_h * 0.24)).bg(rgba(0x5865f226)))
                        .child(
                            div()
                                .absolute()
                                .left(px(10.))
                                .top(px(visual_h * 0.14))
                                .size(px(28.))
                                .rounded_full()
                                .bg(rgba(0x2d303eff))
                                .border_2()
                                .border_color(rgba(0x1a1c26ff)),
                        )
                        .child(
                            div()
                                .absolute()
                                .left(px(10.))
                                .top(px(visual_h * 0.14 + 38.))
                                .w(px((visual_w * 0.56).max(40.)))
                                .h(px(6.))
                                .rounded_full()
                                .bg(rgba(0xffffff16)),
                        )
                        .child(
                            div()
                                .absolute()
                                .left(px(10.))
                                .top(px(visual_h * 0.14 + 50.))
                                .w(px((visual_w * 0.36).max(28.)))
                                .h(px(5.))
                                .rounded_full()
                                .bg(rgba(0xffffff10)),
                        );

                    // Load one lightweight static preview per grid tile using the safe fallback chain:
                    // `thumbnailPreviewSrc` -> `reducedMotionSrc` -> `staticFrameSrc` -> `layers[0].src`.
                    // Full multi-layer animation runs smoothly on the vertical live preview card on hover.
                    let candidates =
                        catalog::effect_preview_urls(&card, self.local.catalog.effects.get(&id));
                    let fx_px_w = (visual_w * scale).round().max(1.) as u32;
                    let fx_px_h = (visual_h * scale).round().max(1.) as u32;
                    let mut preview_el: Option<AnyElement> = None;
                    let mut pending = false;
                    for url in candidates {
                        let key = format!("local-preview:{url}");
                        self.local.pins.insert(key.clone());
                        if let Some(image) = self.images.get(&key).cloned() {
                            if assets::animated(image.bytes()) {
                                let tile_key = format!("local-tile:fx:{id}:{key}");
                                if self.gif_tiles.borrow().decode_failed(&tile_key) {
                                    continue;
                                }
                                preview_el = Some(self.media_tile(
                                    &tile_key,
                                    image,
                                    crate::ui::gif_tiles::TileLook {
                                        pixels: (fx_px_w, fx_px_h),
                                        radius: 8.,
                                        cover: false,
                                        post: None,
                                        wanted: false,
                                    },
                                    cx,
                                ));
                            } else {
                                preview_el = Some(
                                    img(image)
                                        .absolute()
                                        .inset_0()
                                        .size_full()
                                        .object_fit(gpui::ObjectFit::Fill)
                                        .into_any_element(),
                                );
                            }
                            break;
                        }
                        if self.image_has_failed(&key) {
                            continue;
                        }
                        pending = true;
                        self.request_image(key, url);
                        break;
                    }
                    missing += usize::from(preview_missing(preview_el.is_some(), pending));
                    if let Some(el) = preview_el {
                        box_el = box_el.child(el);
                    }
                    div()
                        .w_full()
                        .h(px(layout.visual_h))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(box_el)
                }
                Kind::Frame => {
                    let frame = self.hydrate_studio_frame(id);
                    let (w, t, h) = mock_rect(visual_w, visual_h, frame.as_ref());
                    let (back, front) = frame
                        .as_ref()
                        .map(|f| self.frame_layers(f, w, Some(h), FrameSurface::Preview, visual_h))
                        .unwrap_or_default();
                    div()
                        .w_full()
                        .relative()
                        .h(px(visual_h))
                        .rounded(px(8.))
                        .bg(rgba(0x232634ff))
                        .child(
                            div()
                                .absolute()
                                .left(px((visual_w - w) / 2.))
                                .top(px(t))
                                .w(px(w))
                                .h(px(h))
                                .children(back)
                                .child(
                                    div()
                                        .size_full()
                                        .rounded(px(10.))
                                        .bg(rgba(0x101218cc))
                                        .border_1()
                                        .border_color(rgba(0xffffff14)),
                                )
                                .children(front),
                        )
                }
            };

            // Clean footer row below preview: readable title + tooltip + Equipped pill + ★ Favorite button.
            let is_observed = card.is_observed_fallback();
            let display_title = card.display_label();
            let title_tip: SharedString = if is_observed {
                format!("Observed (seen on a server member • ID {id})").into()
            } else {
                card.label.clone().into()
            };
            let footer = div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(
                    div()
                        .id(SharedString::from(format!("local-card-label-{id}")))
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(px(12.))
                        .font_weight(FontWeight(if is_observed && !is_equipped {
                            500.
                        } else {
                            600.
                        }))
                        .text_color(if is_equipped {
                            rgba(0xffffffff).into()
                        } else if is_observed {
                            color("--text-muted")
                        } else {
                            color("--text-default")
                        })
                        .tooltip(move |_, cx| cx.new(|_| StudioTooltip(title_tip.clone())).into())
                        .child(display_title),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .when(is_equipped, |d| {
                            d.child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded_full()
                                    .bg(rgba(0x23a559e6))
                                    .text_size(px(10.))
                                    .font_weight(FontWeight(700.))
                                    .text_color(rgba(0xffffffff))
                                    .child("Equipped"),
                            )
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!("local-fav-{id}")))
                                .flex_none()
                                .size(px(22.))
                                .rounded_full()
                                .bg(rgba(0x0b0d14aa))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_size(px(12.))
                                .text_color(if is_fav {
                                    rgba(0xfee75cff)
                                } else {
                                    rgba(0xffffffcc)
                                })
                                .hover(|s| s.bg(rgba(0x0b0d14ee)))
                                .child(if is_fav { "★" } else { "☆" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_favorite_item(kind, id, cx);
                                })),
                        ),
                );

            item = item.child(visual).child(footer);
            grid = grid.child(item);
        }

        if total == 0 {
            let empty_msg = match active_filter {
                CatalogFilter::Favorites => {
                    "No favorites in this category yet. Click ☆ on any item to star it!"
                }
                CatalogFilter::Recent => {
                    "No recently used items yet. Equip something to see it here!"
                }
                CatalogFilter::Equipped => "Nothing equipped in this category yet.",
                CatalogFilter::All if !query.is_empty() => "No items match your search.",
                CatalogFilter::All => "Loading items… check back in a moment.",
            };
            col = col.child(
                card_box().child(
                    div()
                        .text_size(px(13.))
                        .text_color(color("--text-muted"))
                        .child(empty_msg),
                ),
            );
        }
        if missing > 0 {
            let (_, reason) = crate::net::studio_image_error_summary();
            let message = if missing == 1 {
                "1 preview unavailable".into()
            } else {
                format!("{missing} previews unavailable")
            };
            let detail = reason.map_or_else(|| message.clone(), |why| format!("{message}. {why}"));
            col = col.child(
                row()
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(12.))
                            .text_color(color("--text-subtle"))
                            .child(detail),
                    )
                    .child(button(
                        "studio-preview-retry",
                        "Retry",
                        false,
                        |this, cx| this.retry_studio_art(cx),
                        cx,
                    )),
            );
        }
        col = col.child(grid);

        // Collapsed advanced manual SKU/URL input.
        let manual_open = self.local.advanced_manual_open;
        col = col.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .pt(px(4.))
                .child(
                    div()
                        .id("toggle-advanced-manual")
                        .cursor_pointer()
                        .text_size(px(12.))
                        .font_weight(FontWeight(600.))
                        .text_color(color("--text-muted"))
                        .hover(|s| s.text_color(color("--text-strong")))
                        .child(if manual_open {
                            "▼ Advanced: Equip by ID or URL"
                        } else {
                            "▶ Advanced: Equip by ID or URL"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.local.advanced_manual_open = !this.local.advanced_manual_open;
                            cx.notify();
                        })),
                )
                .when(manual_open, |d| {
                    d.child(
                        row()
                            .child(field(fields[FIELD_MANUAL].clone()))
                            .child(button(
                                "manual-equip",
                                "Equip",
                                true,
                                |this, cx| this.local_manual(cx),
                                cx,
                            )),
                    )
                }),
        );

        col.into_any_element()
    }

    fn render_studio_tab(
        &mut self,
        target_id: Id,
        owner: Id,
        width: f32,
        fields: &[Entity<Editor>],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_self = target_id == owner;
        let target_editable = self.local_target_editable(target_id);
        let target_label = self.local_user_label(target_id);

        let friend_banner = if !is_self {
            Some(
                card_box()
                    .bg(rgba(0x5865f21f))
                    .border_color(rgba(0x5865f266))
                    .child(
                        row()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(self.render_mini_avatar(target_id, 28.))
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight(650.))
                                            .text_color(color("--text-strong"))
                                            .child(if target_editable {
                                                format!("Editing {target_label}'s look")
                                            } else {
                                                format!("Viewing {target_label}'s look (view-only)")
                                            }),
                                    ),
                            )
                            .child(
                                row()
                                    .child(button(
                                        "target-back-me",
                                        "Back to My Look",
                                        true,
                                        move |this, cx| this.select_local_target(owner, cx),
                                        cx,
                                    ))
                                    .child(danger_button(
                                        "target-remove-friend",
                                        "Remove",
                                        move |this, cx| this.remove_shared_user(target_id, cx),
                                        cx,
                                    )),
                            ),
                    ),
            )
        } else {
            None
        };

        self.local.pins.clear();
        if let Some(id) = self
            .effective_preview_cosmetics(target_id)
            .profile_frame_sku
        {
            self.hydrate_studio_frame(id);
        }
        let two_col = width >= 820.;
        if two_col {
            let left_w = 320.;
            let gap = 18.;
            let catalog_w = (width - left_w - gap - 82.).max(320.);
            let preview_scroll = self.local.studio_preview_scroll.clone();
            let catalog_scroll = self.local.studio_catalog_scroll.clone();
            let left_el =
                self.render_studio_left_column(target_id, owner, left_w, fields, window, cx);
            let right_el = self.render_studio_catalog_column(
                target_id,
                catalog_w,
                target_editable,
                fields,
                window,
                cx,
            );

            div()
                .flex_1()
                .min_h(px(0.))
                .w_full()
                .flex()
                .flex_col()
                .gap(px(10.))
                .children(friend_banner)
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .w_full()
                        .overflow_hidden()
                        .flex()
                        .gap(px(gap))
                        .child(
                            div()
                                .relative()
                                .flex_none()
                                .w(px(left_w + 70.))
                                .h_full()
                                .min_h(px(0.))
                                .child(
                                    div()
                                        .id("studio-sticky-left")
                                        .size_full()
                                        .overflow_y_scroll()
                                        .track_scroll(&preview_scroll)
                                        .pl(px(32.))
                                        .pr(px(10.))
                                        .pb(px(20.))
                                        .child(left_el)
                                        .child(div().w_full().h(px(1.))),
                                )
                                .child(scrollbar::vertical(
                                    preview_scroll,
                                    scrollbar::THIN,
                                    false,
                                    None,
                                )),
                        )
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .min_w_0()
                                .min_h(px(0.))
                                .h_full()
                                .child(
                                    div()
                                        .id("studio-catalog-scroll")
                                        .size_full()
                                        .overflow_y_scroll()
                                        .track_scroll(&catalog_scroll)
                                        .pr(px(14.))
                                        .pb(px(28.))
                                        .child(right_el)
                                        .child(div().w_full().h(px(1.))),
                                )
                                .child(scrollbar::vertical(
                                    catalog_scroll,
                                    scrollbar::THIN,
                                    false,
                                    None,
                                )),
                        ),
                )
                .into_any_element()
        } else {
            let page_scroll = self.local.studio_page_scroll.clone();
            let card_w = (width - 80.).clamp(220., 320.);
            let catalog_w = (width - 16.).max(260.);
            let left_el =
                self.render_studio_left_column(target_id, owner, card_w, fields, window, cx);
            let right_el = self.render_studio_catalog_column(
                target_id,
                catalog_w,
                target_editable,
                fields,
                window,
                cx,
            );

            div()
                .relative()
                .flex_1()
                .min_h(px(0.))
                .w_full()
                .overflow_hidden()
                .child(
                    div()
                        .id("studio-narrow-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&page_scroll)
                        .pr(px(14.))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(14.))
                                .pb(px(28.))
                                .children(friend_banner)
                                .child(div().w_full().flex().justify_center().child(left_el))
                                .child(right_el),
                        )
                        .child(div().w_full().h(px(1.))),
                )
                .child(scrollbar::vertical(
                    page_scroll,
                    scrollbar::THIN,
                    false,
                    None,
                ))
                .into_any_element()
        }
    }

    fn outfit_art(
        &mut self,
        slot: &'static str,
        source: Option<&str>,
        size: (f32, f32),
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let src = source?;
        let (key, image) = if matches!(slot, "plate" | "decoration") && !assets::valid(src) {
            let url = if let Ok(id) = src.parse::<Id>() {
                catalog::art(id, false)
            } else if slot == "decoration"
                && !src.is_empty()
                && src
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                format!(
                    "https://cdn.discordapp.com/avatar-decoration-presets/{src}.png?size=160&passthrough=false"
                )
            } else {
                return None;
            };
            let key = format!("local-preview:{url}");
            self.request_image(key.clone(), url);
            (key.clone(), self.images.get(&key)?.clone())
        } else {
            self.outfit_media(slot, src, cx)?
        };
        self.local.pins.insert(key.clone());
        let scale = window.scale_factor().max(1.);
        if assets::animated(image.bytes()) && !crate::ui::motion::reduced() {
            let pixels = (
                (size.0 * scale).ceil().max(1.) as u32,
                (size.1 * scale).ceil().max(1.) as u32,
            );
            Some(self.media_tile(
                &format!("local-tile:outfit:{key}:{}x{}", pixels.0, pixels.1),
                image,
                crate::ui::gif_tiles::TileLook {
                    pixels,
                    radius: if slot == "avatar" {
                        size.0 / 2.
                    } else if slot == "plate" {
                        8.
                    } else {
                        0.
                    },
                    cover: slot != "decoration",
                    post: None,
                    wanted: true,
                },
                cx,
            ))
        } else {
            Some(outfit_static_img(slot, image).into_any_element())
        }
    }

    fn outfit_portrait(
        &mut self,
        preset: &crate::plugins::local_cosmetics::CosmeticPreset,
        available: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = &preset.cosmetics;
        let user = self.stores.current_user.clone().unwrap_or_default();
        let frame = c
            .profile_frame_sku
            .and_then(|id| self.hydrate_studio_frame(id));
        let w = frame.as_ref().map_or(available, |f| {
            available * available / f.frame_box(available).1.max(1.)
        });
        let h = 248.;
        let banner_h = 96.;
        let geom = outfit_avatar_geometry(banner_h);
        let (top, bottom) = frame.as_ref().map_or((0., 0.), |f| {
            (f.overflow_top * f.scale(w), f.overflow_bottom * f.scale(w))
        });
        let (back, front) = frame
            .as_ref()
            .map(|f| self.frame_layers(f, w, Some(h), FrameSurface::Preview, 1000.))
            .unwrap_or_default();
        let [a, b] = c.theme_colors.unwrap_or([0x343753, 0x191b25]);
        let theme = ProfileTheme::new((a, b), None, crate::ui::theme(), false);
        let (start, end) = theme.card_gradient_stops();
        let banner = self.outfit_art("banner", c.banner.as_deref(), (w, banner_h), window, cx);
        let avatar = if c.custom_avatar.is_some() {
            self.outfit_art(
                "avatar",
                c.custom_avatar.as_deref(),
                (geom.avatar_size, geom.avatar_size),
                window,
                cx,
            )
        } else {
            let (key, url) = crate::ui::avatar_source(&user);
            self.request_image(key.clone(), url);
            self.images
                .get(&key)
                .cloned()
                .map(|i| outfit_static_img("avatar", i).into_any_element())
        };
        let deco = c.avatar_decoration.as_ref().and_then(|d| {
            let sku = d.sku_id.to_string();
            self.outfit_art(
                "decoration",
                Some(d.asset.as_deref().filter(|v| !v.is_empty()).unwrap_or(&sku)),
                (geom.deco_size, geom.deco_size),
                window,
                cx,
            )
        });
        let plate = self.outfit_art(
            "plate",
            c.nameplate_picture.as_deref(),
            (w - 20., 56.),
            window,
            cx,
        );
        let base = Nameplate {
            sku_id: 0,
            label: String::new(),
            palette: c.nameplate_palette.clone().unwrap_or_default(),
        }
        .background(false)
        .unwrap_or(0x191b25);
        let effect = c.profile_effect_sku.and_then(|sku| {
            if let Some(fx) = self.local.catalog.effects.get(&sku) {
                let mut pe = self.profile_effects.borrow_mut();
                if pe.store.get(sku).is_none() {
                    pe.store.insert_for(sku, fx.clone());
                }
            }
            self.profile_effect_layer(
                &format!("outfit:{}", preset.id),
                sku,
                crate::ui::profile_effects::Surface::profile(w, false).without_intro_delay(),
                window,
                cx,
            )
        });
        let portrait = div()
            .relative()
            .size_full()
            .rounded(px(9.))
            .overflow_hidden()
            .bg(linear_gradient(
                180.,
                linear_color_stop(start, 0.),
                linear_color_stop(end, 1.),
            ))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(banner_h))
                    .rounded_t(px(9.))
                    .overflow_hidden()
                    .bg(linear_gradient(
                        135.,
                        linear_color_stop(rgba((a << 8) | 255), 0.),
                        linear_color_stop(rgba((b << 8) | 255), 1.),
                    ))
                    .children(banner),
            )
            .child(
                div()
                    .absolute()
                    .left(px(geom.ring_left))
                    .top(px(geom.ring_top))
                    .size(px(geom.ring_size))
                    .rounded_full()
                    .bg(start)
                    .child(
                        div()
                            .absolute()
                            .left(px(geom.avatar_offset))
                            .top(px(geom.avatar_offset))
                            .size(px(geom.avatar_size))
                            .rounded_full()
                            .overflow_hidden()
                            .bg(rgba(0x5865f2ff))
                            .children(avatar),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(geom.deco_offset))
                            .top(px(geom.deco_offset))
                            .size(px(geom.deco_size))
                            .children(deco),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .left(px(10.))
                    .right(px(10.))
                    .top(px(158.))
                    .h(px(56.))
                    .rounded(px(8.))
                    .overflow_hidden()
                    .bg(rgba((base << 8) | 220))
                    .children(plate)
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .bg(linear_gradient(
                                90.,
                                linear_color_stop(rgba(0x00000088), 0.),
                                linear_color_stop(rgba(0x00000018), 1.),
                            ))
                            .px(px(10.))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .text_color(rgba(0xffffffff))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight(700.))
                                    .child(name_styles::name(
                                        format!("outfit-name-{}", preset.id),
                                        user.display_name().to_owned(),
                                        c.name_style
                                            .as_ref()
                                            .or(user.display_name_styles.as_deref()),
                                        name_styles::Display::Animated,
                                    )),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .child(format!("@{}", user.username)),
                            ),
                    ),
            )
            .children(effect);
        div()
            .flex_none()
            .flex()
            .justify_center()
            .pt(px(top + 6.))
            .pb(px(bottom + 6.))
            .child(
                div()
                    .relative()
                    .w(px(w))
                    .h(px(h))
                    .children(back)
                    .child(portrait)
                    .children(front),
            )
            .into_any_element()
    }

    fn render_outfits_tab(
        &mut self,
        window: &Window,
        width: f32,
        fields: &[Entity<Editor>],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Bound simultaneous effect instances and pinned media, even for large libraries.
        const PAGE: usize = 9;
        self.local.pins.clear();
        let pages = self.local.qol.presets.len().div_ceil(PAGE);
        let page = self.local.outfit_page.min(pages.saturating_sub(1));
        self.local.outfit_page = page;
        let presets = self.local.qol.presets[page * PAGE..]
            .iter()
            .take(PAGE)
            .cloned()
            .collect::<Vec<_>>();

        let editing_id = self.local.editing_preset_id.clone();

        let mut col = div().w_full().flex().flex_col().gap(px(12.));

        // "+ Save Current Look" card.
        let save_editor = fields[FIELD_PRESET].clone();
        col = col.child(
            card_box()
                .border_color(rgba(0x5865f266))
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight(700.))
                        .text_color(color("--text-strong"))
                        .child("+ Save Current Look"),
                )
                .child(row().child(field(save_editor.clone())).child(button(
                    "outfit-save-new",
                    "Save Outfit",
                    true,
                    move |this, cx| {
                        let name = save_editor.read(cx).text().to_owned();
                        if name.trim().is_empty() {
                            this.local.status = "Give your outfit a name first!".to_owned();
                            cx.notify();
                            return;
                        }
                        this.save_preset(name, cx);
                        save_editor.update(cx, |e, _| e.set_text(""));
                    },
                    cx,
                ))),
        );

        if presets.is_empty() {
            col = col.child(
                card_box().child(
                    div()
                        .text_size(px(13.))
                        .text_color(color("--text-muted"))
                        .child(
                            "Save your first look above. Select an outfit here to wear it again.",
                        ),
                ),
            );
            return col.into_any_element();
        }

        if pages > 1 {
            let mut nav = row();
            for index in 0..pages {
                nav = nav.child(button(
                    SharedString::from(format!("outfit-page-{index}")),
                    SharedString::from((index + 1).to_string()),
                    index == page,
                    move |this, cx| {
                        this.local.outfit_page = index;
                        cx.notify();
                    },
                    cx,
                ));
            }
            col = col.child(nav);
        }
        let card_w = outfit_width(width);
        let mut grid = div().w_full().flex().flex_wrap().gap(px(10.));

        for preset in presets {
            let is_active = self.local.data == preset.cosmetics;
            let is_renaming = editing_id.as_deref() == Some(preset.id.as_str());
            let pid_equip = preset.id.clone();
            let pid_share = preset.id.clone();
            let pid_update = preset.id.clone();
            let pid_rename = preset.id.clone();
            let pid_rename_save = preset.id.clone();
            let pid_del = preset.id.clone();
            let cur_name = preset.name.clone();
            let rename_editor = fields[FIELD_PRESET_RENAME].clone();
            let rename_save_editor = fields[FIELD_PRESET_RENAME].clone();

            let mut card = div()
                .relative()
                .w(px(card_w))
                .rounded(px(10.))
                .overflow_hidden()
                .bg(color("--background-base-lower"))
                .border_1()
                .border_color(if is_active {
                    rgba(0x23a559ff).into()
                } else {
                    color("--border-subtle")
                })
                .flex()
                .flex_col();

            card = card
                .child(
                    div()
                        .relative()
                        .w_full()
                        .child(self.outfit_portrait(&preset, (card_w - 16.).max(40.), window, cx))
                        .when(is_active, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .top(px(8.))
                                    .right(px(8.))
                                    .child(
                                        chip("Equipped ✓", 0x23a559ee, 0xffffffff)
                                            .border_1()
                                            .border_color(rgba(0x0b0d14aa))
                                            .shadow_sm(),
                                    ),
                            )
                        }),
                );
            let mut body = div()
                .mt_auto()
                .p(px(10.))
                .flex()
                .flex_col()
                .gap(px(8.));
            if is_renaming {
                body = body.child(
                    row()
                        .child(field(rename_editor))
                        .child(button(
                            SharedString::from(format!("outfit-rename-save-{}", preset.id)),
                            "Save",
                            true,
                            move |this, cx| {
                                let next = rename_save_editor.read(cx).text().to_owned();
                                this.rename_preset(&pid_rename_save, next, cx);
                            },
                            cx,
                        ))
                        .child(button(
                            SharedString::from(format!("outfit-rename-cancel-{}", preset.id)),
                            "Cancel",
                            false,
                            |this, cx| {
                                this.local.editing_preset_id = None;
                                cx.notify();
                            },
                            cx,
                        )),
                );
            } else {
                body = body.child(
                    div()
                        .truncate()
                        .text_size(px(14.))
                        .font_weight(FontWeight(700.))
                        .text_color(color("--text-strong"))
                        .child(preset.name.clone()),
                );
            }

            body = body.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                uniform_action_button(
                                    SharedString::from(format!("outfit-equip-{}", preset.id)),
                                    if is_active { "Equipped" } else { "Equip" },
                                    !is_active,
                                    false,
                                    move |this, cx| this.apply_preset(&pid_equip, cx),
                                    cx,
                                )
                                .flex_1()
                                .min_w_0()
                                .h(px(30.)),
                            )
                            .child(
                                uniform_action_button(
                                    SharedString::from(format!("outfit-share-{}", preset.id)),
                                    "Equip & Share",
                                    false,
                                    false,
                                    move |this, cx| this.apply_and_share_preset(&pid_share, cx),
                                    cx,
                                )
                                .flex_1()
                                .min_w_0()
                                .h(px(30.)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                uniform_action_button(
                                    SharedString::from(format!("outfit-update-{}", preset.id)),
                                    "Update",
                                    false,
                                    false,
                                    move |this, cx| this.update_preset(&pid_update, cx),
                                    cx,
                                )
                                .flex_1()
                                .min_w_0()
                                .h(px(28.)),
                            )
                            .child(
                                uniform_action_button(
                                    SharedString::from(format!("outfit-rename-{}", preset.id)),
                                    "Rename",
                                    false,
                                    false,
                                    move |this, cx| {
                                        if let Some(f) =
                                            this.local.fields.get(FIELD_PRESET_RENAME).cloned()
                                        {
                                            f.update(cx, |e, _| e.set_text(&cur_name));
                                        }
                                        this.local.editing_preset_id = Some(pid_rename.clone());
                                        cx.notify();
                                    },
                                    cx,
                                )
                                .flex_1()
                                .min_w_0()
                                .h(px(28.)),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("outfit-del-{}", preset.id)))
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(28.))
                                    .px(px(6.))
                                    .rounded(px(7.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .cursor_pointer()
                                    .bg(rgba(0xda373c26))
                                    .hover(|s| s.bg(rgba(0xda373c55)))
                                    .text_color(rgba(0xff8c90ff))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight(600.))
                                    .child(div().truncate().child("Delete"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.delete_preset(&pid_del, cx)
                                    })),
                            ),
                    ),
            );

            // Auto-Outfit rule badges + compact inline editor.
            let has_focus_rule = preset.auto_rule.on_focus_mode;
            let game_rule = preset.auto_rule.on_game_name.clone();
            let rule_editing =
                self.local.editing_rule_preset_id.as_deref() == Some(preset.id.as_str());
            let pid_rule_toggle = preset.id.clone();
            let pid_focus = preset.id.clone();
            let pid_game_clear = preset.id.clone();
            let pid_game_pick = preset.id.clone();
            let rule_for_focus = preset.auto_rule.clone();
            let rule_for_clear = preset.auto_rule.clone();
            let rule_for_pick = preset.auto_rule.clone();
            let active_game_name = self.detect.store.visible_game().map(|g| g.name.clone());

            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .pt(px(2.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(4.))
                            .when(has_focus_rule, |r| {
                                r.child(
                                    div()
                                        .px(px(6.))
                                        .py(px(2.))
                                        .rounded(px(5.))
                                        .bg(color("--background-mod-subtle"))
                                        .border_1()
                                        .border_color(color("--border-subtle"))
                                        .text_size(px(10.))
                                        .font_weight(FontWeight(600.))
                                        .text_color(color("--text-brand"))
                                        .child("Focus Mode"),
                                )
                            })
                            .when_some(game_rule.clone(), |r, gname| {
                                r.child(
                                    div()
                                        .px(px(6.))
                                        .py(px(2.))
                                        .rounded(px(5.))
                                        .bg(color("--background-mod-subtle"))
                                        .border_1()
                                        .border_color(color("--border-subtle"))
                                        .text_size(px(10.))
                                        .font_weight(FontWeight(600.))
                                        .text_color(color("--text-feedback-positive"))
                                        .truncate()
                                        .child(format!("Game: {gname}")),
                                )
                            })
                            .child(
                                div()
                                    .id(SharedString::from(format!("outfit-rule-btn-{}", preset.id)))
                                    .px(px(6.))
                                    .py(px(2.))
                                    .rounded(px(5.))
                                    .bg(color("--background-mod-subtle"))
                                    .border_1()
                                    .border_color(color("--border-subtle"))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(color("--interactive-background-hover")))
                                    .text_size(px(10.))
                                    .font_weight(FontWeight(500.))
                                    .text_color(color("--text-subtle"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.local.editing_rule_preset_id.as_deref()
                                            == Some(pid_rule_toggle.as_str())
                                        {
                                            this.local.editing_rule_preset_id = None;
                                        } else {
                                            this.local.editing_rule_preset_id =
                                                Some(pid_rule_toggle.clone());
                                        }
                                        cx.notify();
                                    }))
                                    .child(if rule_editing {
                                        "Done Rule"
                                    } else {
                                        "Auto-Rule"
                                    }),
                            ),
                    )
                    .when(rule_editing, |panel| {
                        panel.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(5.))
                                .p(px(6.))
                                .rounded(px(6.))
                                .bg(color("--background-base-low"))
                                .border_1()
                                .border_color(color("--border-subtle"))
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "outfit-rule-focus-{}",
                                            preset.id
                                        )))
                                        .px(px(7.))
                                        .py(px(3.))
                                        .rounded(px(5.))
                                        .cursor_pointer()
                                        .border_1()
                                        .border_color(if has_focus_rule {
                                            color("--background-brand")
                                        } else {
                                            color("--border-subtle")
                                        })
                                        .bg(if has_focus_rule {
                                            color("--background-brand")
                                        } else {
                                            color("--background-mod-subtle")
                                        })
                                        .text_size(px(10.5))
                                        .text_color(if has_focus_rule {
                                            gpui::white()
                                        } else {
                                            color("--text-default").into()
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let mut next = rule_for_focus.clone();
                                            next.on_focus_mode = !next.on_focus_mode;
                                            this.update_preset_auto_rule(&pid_focus, next, cx);
                                        }))
                                        .child(if has_focus_rule {
                                            "✓ Focus Mode"
                                        } else {
                                            "During Focus Mode"
                                        }),
                                )
                                .when_some(active_game_name.clone(), |row, gname| {
                                    let gname_set = gname.clone();
                                    row.child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "outfit-rule-game-set-{}",
                                                preset.id
                                            )))
                                            .px(px(7.))
                                            .py(px(3.))
                                            .rounded(px(5.))
                                            .cursor_pointer()
                                            .border_1()
                                            .border_color(color("--border-subtle"))
                                            .bg(color("--background-mod-subtle"))
                                            .hover(|s| {
                                                s.bg(color("--interactive-background-hover"))
                                            })
                                            .text_size(px(10.5))
                                            .text_color(color("--text-default"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let mut next = rule_for_pick.clone();
                                                next.on_game_name = Some(gname_set.clone());
                                                this.update_preset_auto_rule(
                                                    &pid_game_pick,
                                                    next,
                                                    cx,
                                                );
                                            }))
                                            .child(format!("Use \"{gname}\"")),
                                    )
                                })
                                .when(game_rule.is_some(), |row| {
                                    row.child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "outfit-rule-game-clr-{}",
                                                preset.id
                                            )))
                                            .px(px(7.))
                                            .py(px(3.))
                                            .rounded(px(5.))
                                            .cursor_pointer()
                                            .border_1()
                                            .border_color(color("--border-subtle"))
                                            .bg(color("--background-mod-subtle"))
                                            .hover(|s| {
                                                s.bg(color("--interactive-background-hover"))
                                            })
                                            .text_size(px(10.5))
                                            .text_color(color(
                                                "--control-critical-secondary-text-default",
                                            ))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let mut next = rule_for_clear.clone();
                                                next.on_game_name = None;
                                                this.update_preset_auto_rule(
                                                    &pid_game_clear,
                                                    next,
                                                    cx,
                                                );
                                            }))
                                            .child("Clear Game"),
                                    )
                                }),
                        )
                    }),
            );

            card = card.child(body);
            grid = grid.child(card);
        }

        col.child(grid).into_any_element()
    }

    pub(super) fn decorations_workspace(
        &mut self,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !crate::plugin_on!("LocalCosmetics") {
            return div().into_any_element();
        }
        let Some(owner) = self.local.owner else {
            return div().into_any_element();
        };
        const FIELD_PROMPTS: [&str; 8] = [
            "Search decorations by name…",
            "Item ID, asset hash, or URL",
            "Paste gravecord-decor:v1: code or JSON",
            "Name this outfit (e.g. Cozy Night)",
            "https://example.com/banner.gif",
            "New outfit name",
            "https://example.com/avatar.gif",
            "Filter friends, server, or item",
        ];
        if self.local.fields.len() < FIELD_PROMPTS.len() {
            let start = self.local.fields.len();
            for (i, prompt) in FIELD_PROMPTS.into_iter().enumerate().skip(start) {
                let e = cx.new(|cx| {
                    let style = if i == FIELD_FRIENDS_SEARCH {
                        super::search::field_style()
                    } else {
                        crate::ui::editor_style()
                    };
                    let mut e = Editor::new(style, cx);
                    e.set_single_line(true);
                    e.set_placeholder(prompt.to_owned());
                    e
                });
                self.local.events.push(cx.subscribe(
                    &e,
                    move |this, _, event: &EditorEvent, cx| {
                        if i == FIELD_SEARCH && matches!(event, EditorEvent::Edited) {
                            this.local.page = 0;
                        }
                        if i == FIELD_BANNER_URL && matches!(event, EditorEvent::Edited) {
                            this.local.banner_url_status = None;
                        }
                        if i == FIELD_AVATAR_URL && matches!(event, EditorEvent::Edited) {
                            this.local.avatar_url_status = None;
                        }
                        cx.notify();
                    },
                ));
                self.local.fields.push(e);
            }
        }

        let target_id = self.local_active_target().unwrap_or(owner);
        let fields = self.local.fields.clone();
        let active_section = self.local.section;
        let outfit_count = self.local.qol.presets.len();
        let friend_count = self.local.shared.entries.len();

        // Clean 3-Tab Sub-Navigation (`Studio` | `Outfits` | `Friends & Sync`).
        let nav_items: [(StudioSection, String); 3] = [
            (StudioSection::Studio, "Studio".to_owned()),
            (
                StudioSection::Outfits,
                if outfit_count > 0 {
                    format!("Outfits ({outfit_count})")
                } else {
                    "Outfits".to_owned()
                },
            ),
            (
                StudioSection::FriendsSync,
                if friend_count > 0 {
                    format!("Friends & Sync ({friend_count})")
                } else {
                    "Friends & Sync".to_owned()
                },
            ),
        ];

        let mut nav = div()
            .flex_none()
            .flex()
            .w_full()
            .gap(px(4.))
            .p(px(4.))
            .rounded(px(10.))
            .bg(color("--background-base-lower"))
            .border_1()
            .border_color(color("--border-subtle"));
        for (sec, label) in nav_items {
            let active = sec == active_section;
            nav = nav.child(
                div()
                    .id(SharedString::from(format!("lc-nav-{label}")))
                    .flex_1()
                    .min_w_0()
                    .py(px(8.))
                    .px(px(6.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(if active {
                        rgba(0x5865f2ff)
                    } else {
                        rgba(0x00000000)
                    })
                    .hover(|s| {
                        s.bg(if active {
                            rgba(0x5865f2ff)
                        } else {
                            rgba(0xffffff12)
                        })
                    })
                    .text_size(px(13.))
                    .font_weight(FontWeight(if active { 700. } else { 600. }))
                    .text_color(if active {
                        rgba(0xffffffff).into()
                    } else {
                        color("--text-default")
                    })
                    .child(div().truncate().child(label))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_studio_hover(None, cx);
                        this.local.section = sec;
                        this.retry_outfit_images();
                        this.local.reset_menu_open = false;
                        cx.notify();
                    })),
            );
        }

        let body = match active_section {
            StudioSection::Studio => {
                self.render_studio_tab(target_id, owner, width, &fields, window, cx)
            }
            StudioSection::Outfits | StudioSection::FriendsSync => {
                let inner_w = (width - 14.).min(960.);
                let scroll = match active_section {
                    StudioSection::Outfits => self.local.outfits_scroll.clone(),
                    StudioSection::FriendsSync => self.local.friends_sync_scroll.clone(),
                    StudioSection::Studio => unreachable!(),
                };
                let content = match active_section {
                    StudioSection::Outfits => self.render_outfits_tab(window, inner_w, &fields, cx),
                    StudioSection::FriendsSync => {
                        self.render_friends_sync_tab(inner_w, &fields, window, cx)
                    }
                    StudioSection::Studio => unreachable!(),
                };
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("studio-secondary-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .pr(px(12.))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .justify_center()
                                    .pb(px(56.))
                                    .child(div().w_full().max_w(px(960.)).child(content)),
                            )
                            .child(div().flex_none().w_full().h(px(20.))),
                    )
                    .child(scrollbar::vertical(scroll, scrollbar::THIN, false, None))
                    .into_any_element()
            }
        };

        div()
            .size_full()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .text_color(color("--text-default"))
            .child(nav)
            .child(body)
            .into_any_element()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct OutfitAvatarGeometry {
    avatar_size: f32,
    ring_border: f32,
    ring_size: f32,
    ring_left: f32,
    ring_top: f32,
    avatar_offset: f32,
    deco_size: f32,
    deco_offset: f32,
}

fn outfit_avatar_geometry(banner_h: f32) -> OutfitAvatarGeometry {
    let avatar_size = 72.0;
    let ring_border = 4.0;
    let ring_size = avatar_size + ring_border * 2.0;
    let ring_left = 14.0;
    let ring_top = banner_h - ring_size / 2.0;
    let avatar_offset = ring_border;
    // Match Discord's 1.20x avatar decoration proportion (`member_avatars::Size::PanelTile`).
    let deco_size = avatar_size * 1.2;
    let deco_offset = avatar_offset - (deco_size - avatar_size) / 2.0;
    OutfitAvatarGeometry {
        avatar_size,
        ring_border,
        ring_size,
        ring_left,
        ring_top,
        avatar_offset,
        deco_size,
        deco_offset,
    }
}

fn outfit_static_img(slot: &str, image: std::sync::Arc<gpui::Image>) -> gpui::Img {
    let base = img(image).absolute().inset_0().size_full();
    match slot {
        "avatar" => base.rounded_full().object_fit(gpui::ObjectFit::Cover),
        "decoration" => base.object_fit(gpui::ObjectFit::Contain),
        "plate" => base.rounded(px(8.)).object_fit(gpui::ObjectFit::Cover),
        "banner" => base.rounded_t(px(9.)).object_fit(gpui::ObjectFit::Cover),
        _ => base.object_fit(gpui::ObjectFit::Cover),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outfit_avatar_img_sets_rounded_full_and_cover_fit() {
        let image =
            std::sync::Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, Vec::new()));
        let mut avatar = outfit_static_img("avatar", image.clone());
        let radii = &avatar.style().corner_radii;
        assert!(radii.top_left.is_some());
        assert!(radii.top_right.is_some());
        assert!(radii.bottom_right.is_some());
        assert!(radii.bottom_left.is_some());

        let mut deco = outfit_static_img("decoration", image);
        assert!(deco.style().corner_radii.top_left.is_none());
    }

    #[test]
    fn outfit_avatar_geometry_centers_1_2x_decoration_on_banner_seam() {
        let g = outfit_avatar_geometry(96.0);
        assert!((g.deco_size / g.avatar_size - 1.2).abs() < 1e-4);
        assert!((g.avatar_offset + g.avatar_size / 2.0 - g.ring_size / 2.0).abs() < 1e-4);
        assert!((g.deco_offset + g.deco_size / 2.0 - g.ring_size / 2.0).abs() < 1e-4);
        assert!((g.ring_top + g.ring_size / 2.0 - 96.0).abs() < 1e-4);
        assert!(g.ring_left + g.deco_offset >= 0.0);
        assert!(g.ring_top + g.deco_offset >= 0.0);
        assert!(g.ring_top + g.deco_offset + g.deco_size < 158.0);
    }

    #[test]
    fn outfit_grid_reserves_gaps_and_caps_portrait_width() {
        for (width, columns) in [
            (180., 1.),
            (449., 1.),
            (450., 2.),
            (680., 3.),
            (860., 3.),
            (910., 4.),
        ] {
            let card = outfit_width(width);
            assert!((220f32.min(width)..=260.).contains(&card));
            assert!(card * columns + 10. * (columns - 1.) <= width);
        }
    }

    #[test]
    fn nameplate_catalog_layout_uses_wide_non_squished_strips() {
        let wide = catalog_grid_layout(Kind::Nameplate, 820.);
        assert_eq!(wide.cols, 3);
        let wide_ratio = wide.visual_w / wide.visual_h;
        assert!(
            (3.2..=4.6).contains(&wide_ratio),
            "3-col nameplate ratio should stay realistic, got {wide_ratio}"
        );

        let medium = catalog_grid_layout(Kind::Nameplate, 580.);
        assert_eq!(medium.cols, 2);
        let med_ratio = medium.visual_w / medium.visual_h;
        assert!(
            (3.2..=4.8).contains(&med_ratio),
            "2-col nameplate ratio should stay realistic, got {med_ratio}"
        );

        let narrow = catalog_grid_layout(Kind::Nameplate, 320.);
        assert_eq!(narrow.cols, 1);
        assert!(narrow.visual_h >= 56. && narrow.visual_h <= 68.);
    }

    #[test]
    fn aligned_bounds() {
        let (w, h) = effect_rect(170., 200.);
        assert!((w / h - 300. / 468f32).abs() < 0.001);
        let f = Frame {
            sku: "1".into(),
            inner_width: 300.,
            overflow_top: 95.,
            overflow_bottom: 40.,
            overflow_horizontal: 64.,
            layers: vec![],
        };
        let (w, t, h) = mock_rect(160., 180., Some(&f));
        let (left, bw) = f.frame_box(w);
        assert!((160. - w) / 2. + left >= 0. && bw <= 160.);
        assert!(t >= f.scale(w) * 95. && t + h + f.scale(w) * 40. <= 180.);
    }
    #[test]
    fn decoration_effect_and_frame_layouts_preserve_natural_proportions() {
        let deco = catalog_grid_layout(Kind::Decoration, 600.);
        assert!((deco.visual_w - deco.visual_h).abs() < 1e-3);

        let fx = catalog_grid_layout(Kind::Effect, 600.);
        assert!(fx.visual_h > fx.visual_w * 1.2);

        let frame = catalog_grid_layout(Kind::Frame, 600.);
        assert!(frame.visual_h > frame.visual_w);
    }
}
