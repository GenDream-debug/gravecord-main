//! Ultra user-friendly 3-tab Cosmetics Studio (`Studio` / `Outfits` / `Friends & Sync`).
//! Preserves 100% compatibility with `gravecord-decor:v1:` codes, attachment banner sharing,
//! click-through effects/frames, and `LocalCosmetics` opt-in gating.
use crate::editor::{Editor, EditorEvent};
use crate::plugins::local_cosmetics::{
    allow_others_to_edit, auto_import_from_chat, decode_share, is_safe_http_url, set_setting,
    sharing_enabled,
};
use crate::ui::{
    Root, color,
    local_cosmetics::{CatalogFilter, MediaHydration, StudioSection, assets, catalog},
    name_styles,
    profile_editor::Kind,
    profile_frames::FrameSurface,
};
use dc_state::{Id, User, collectibles::AvatarDecoration};
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, FontWeight, SharedString, Window, div, img,
    linear_color_stop, linear_gradient, prelude::*, px, rgba,
};

const PAGE: usize = 32;
const FIELD_SEARCH: usize = 0;
const FIELD_MANUAL: usize = 1;
const FIELD_IMPORT: usize = 2;
const FIELD_PRESET: usize = 3;
const FIELD_BANNER_URL: usize = 4;
const FIELD_PRESET_RENAME: usize = 5;

const TABS: [(Kind, &str); 4] = [
    (Kind::Decoration, "Avatar Deco"),
    (Kind::Nameplate, "Nameplates"),
    (Kind::Effect, "Effects"),
    (Kind::Frame, "Frames"),
];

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

fn pill_button(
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

fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    active: bool,
    action: impl Fn(&mut Root, &mut Context<Root>) + 'static,
    cx: &mut Context<Root>,
) -> AnyElement {
    pill_button(id, label, active, false, action, cx)
}

fn danger_button(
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

fn toggle_switch_row(
    id: impl Into<SharedString>,
    title: &'static str,
    description: &'static str,
    on: bool,
    action: impl Fn(&mut Root, &mut Context<Root>) + 'static,
    cx: &mut Context<Root>,
) -> AnyElement {
    div()
        .id(id.into())
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .p(px(10.))
        .rounded(px(8.))
        .bg(color("--background-surface-higher"))
        .hover(|s| s.bg(color("--interactive-background-hover")))
        .on_click(cx.listener(move |this, _, _, cx| action(this, cx)))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight(650.))
                        .text_color(color("--text-strong"))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(color("--text-muted"))
                        .child(description),
                ),
        )
        .child(
            div()
                .flex_none()
                .w(px(40.))
                .h(px(22.))
                .rounded_full()
                .p(px(3.))
                .flex()
                .items_center()
                .justify_end()
                .when(!on, |d| d.justify_start())
                .bg(if on {
                    rgba(0x23a559ff)
                } else {
                    rgba(0x80848eff)
                })
                .child(div().size(px(16.)).rounded_full().bg(rgba(0xffffffff))),
        )
        .into_any_element()
}

fn chip(label: impl Into<SharedString>, bg_hex: u32, fg_hex: u32) -> gpui::Div {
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

fn row() -> gpui::Div {
    div().flex().flex_wrap().items_center().gap(px(6.))
}

fn field(editor: Entity<Editor>) -> gpui::Div {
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

fn card_box() -> gpui::Div {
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
        .px(px(9.))
        .py(px(4.))
        .rounded_full()
        .bg(rgba(0x0b0d14b8))
        .border_1()
        .border_color(rgba(0xffffff2e))
        .hover(|s| s.bg(rgba(0x5865f2e6)).border_color(rgba(0xffffff55)))
        .text_size(px(11.))
        .font_weight(FontWeight(650.))
        .text_color(rgba(0xffffffff))
        .child(label.into())
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            action(this, cx);
        }))
        .into_any_element()
}

impl Root {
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

    fn select_local_target(&mut self, target: Id, cx: &mut Context<Self>) {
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

    fn local_import_text(&mut self, raw: &str, cx: &mut Context<Self>) {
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

    fn local_copy_share(&mut self, group_pack: bool, to_chat: bool, cx: &mut Context<Self>) {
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

    fn render_mini_avatar(&self, uid: Id, size_px: f32) -> AnyElement {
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

    fn local_preview(
        &self,
        target_id: Id,
        width: f32,
        target_editable: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let user = self.preview_user_for(target_id);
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
                Kind::Effect => c.profile_effect_sku = Some(h_id),
                Kind::Frame => c.profile_frame_sku = Some(h_id),
            }
        }
        let [a, b] = c.theme_colors.unwrap_or([0x343753, 0x191b25]);
        let height = 212.;
        let live_banner = (c.banner.is_some() || c.nameplate_picture.is_none())
            .then(|| self.live_banner_in(user.id, None, width, height, cx))
            .flatten();
        let bg = if live_banner.is_some() {
            None
        } else {
            self.local_media(user.id, "banner")
                .map(|(_, i)| i)
                .or_else(|| self.local_media(user.id, "plate").map(|(_, i)| i))
                .or_else(|| {
                    self.local_plate(&user)
                        .and_then(|p| self.images.get(&format!("nameplate:{}", p.sku_id)).cloned())
                })
                .or_else(|| self.profile_banner_image_in(user.id, None))
        };
        let eff_frame = c
            .profile_frame_sku
            .and_then(|id| self.local.catalog.frames.get(&id).cloned());
        let (back, front) = eff_frame
            .as_ref()
            .map(|f| self.frame_layers(f, width, Some(height), FrameSurface::Preview, 1000.))
            .or_else(|| {
                self.profile_frame_in(user.id, None).map(|f| {
                    self.frame_layers(&f, width, Some(height), FrameSurface::Preview, 1000.)
                })
            })
            .unwrap_or_default();
        let fx_sku = c
            .profile_effect_sku
            .or_else(|| self.profile_effect_sku_in(user.id, None));
        let fx = fx_sku.and_then(|sku| {
            self.profile_effect_layer(
                "local-preview",
                sku,
                crate::ui::profile_effects::Surface::profile(width, false),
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

        let mut card = div()
            .relative()
            .flex_none()
            .w_full()
            .h(px(height))
            .rounded(px(16.))
            .overflow_hidden()
            .bg(linear_gradient(
                150.,
                linear_color_stop(rgba((a << 8) | 255), 0.),
                linear_color_stop(rgba((b << 8) | 255), 1.),
            ))
            .children(if let Some(live) = live_banner {
                Some(live)
            } else {
                bg.map(|image| {
                    img(image)
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(gpui::ObjectFit::Cover)
                        .into_any_element()
                })
            })
            .children(back)
            .child(div().absolute().inset_0().bg(linear_gradient(
                180.,
                linear_color_stop(rgba(0x02030a04), 0.),
                linear_color_stop(rgba(0x050610e8), 1.),
            )));

        // Direct-click Banner hotspot spanning the upper background.
        if target_editable {
            card = card.child(
                div()
                    .id("hero-hotspot-banner")
                    .absolute()
                    .inset_0()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.local.banner_popover_open = !this.local.banner_popover_open;
                        this.local.reset_menu_open = false;
                        cx.notify();
                    })),
            );
        }

        // Avatar & Name row with direct-click hotspots to jump to Avatar Deco / Nameplates.
        let avatar_el = self.profile_avatar_in(&user, None, &status, cx);
        let avatar_hotspot = if target_editable {
            div()
                .id("hero-hotspot-avatar")
                .relative()
                .flex_none()
                .cursor_pointer()
                .child(avatar_el)
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.local.tab = Some(Kind::Decoration);
                    this.local.banner_popover_open = false;
                    this.local.page = 0;
                    cx.notify();
                }))
                .into_any_element()
        } else {
            avatar_el.into_any_element()
        };

        let name_block = div()
            .id("hero-hotspot-name")
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(px(4.))
            .when(target_editable, |d| {
                d.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.local.tab = Some(Kind::Nameplate);
                    this.local.banner_popover_open = false;
                    this.local.page = 0;
                    cx.notify();
                }))
            })
            .child(
                div()
                    .truncate()
                    .text_size(px(22.))
                    .font_weight(FontWeight(700.))
                    .text_color(rgba(0xffffffff))
                    .child(name_styles::name(
                        "local-display",
                        user.display_name().to_owned(),
                        style.as_ref(),
                        name_styles::Display::Animated,
                    )),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(14.))
                    .text_color(rgba(0xffffffdc))
                    .child(format!("@{}", user.username)),
            );

        card = card
            .child(
                div()
                    .absolute()
                    .bottom(px(24.))
                    .left(px(20.))
                    .right(px(20.))
                    .flex()
                    .gap(px(16.))
                    .items_center()
                    .child(avatar_hotspot)
                    .child(name_block),
            )
            .children(fx)
            .children(front);

        // Sleek floating quick-jump pills on the hero card (rendered above visuals so always readable).
        if target_editable {
            card = card
                .child(div().absolute().top(px(12.)).left(px(12.)).child(hero_pill(
                    "hero-pill-banner",
                    if self.local.banner_popover_open {
                        "Close Banner"
                    } else {
                        "Edit Banner"
                    },
                    |this, cx| {
                        this.local.banner_popover_open = !this.local.banner_popover_open;
                        this.local.reset_menu_open = false;
                        if this.local.banner_popover_open {
                            let current_url = this
                                .local_active_target()
                                .and_then(|t| this.local_cosmetics_of_target(t))
                                .and_then(|c| c.banner.clone())
                                .filter(|u| is_safe_http_url(u))
                                .unwrap_or_default();
                            if let Some(f) = this.local.fields.get(FIELD_BANNER_URL).cloned() {
                                f.update(cx, |e, _| e.set_text(&current_url));
                            }
                        }
                        cx.notify();
                    },
                    cx,
                )))
                .child(
                    div()
                        .absolute()
                        .top(px(12.))
                        .right(px(12.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(hero_pill(
                            "hero-pill-effect",
                            "Effect",
                            |this, cx| {
                                this.local.tab = Some(Kind::Effect);
                                this.local.banner_popover_open = false;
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
                                this.local.page = 0;
                                cx.notify();
                            },
                            cx,
                        )),
                );
        }

        card.child(preview_corners()).into_any_element()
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
        let kind = self.local.tab.unwrap_or(Kind::Decoration);
        let query = fields[FIELD_SEARCH].read(cx).text().trim().to_lowercase();
        let active_filter = self.local.catalog_filter;

        let mut col = div().flex().flex_col().gap(px(12.));

        // Clear banner when editing or viewing someone else's look.
        if !is_self {
            col = col.child(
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
            );
        }

        // Interactive Hero Live Preview Card.
        col = col.child(self.local_preview(target_id, width, target_editable, window, cx));

        // Quick Banner Popover (inline under hero so never clipped).
        if self.local.banner_popover_open && target_editable {
            col = col.child(self.quick_banner_popover(
                target_id,
                fields[FIELD_BANNER_URL].clone(),
                cx,
            ));
        }

        // Primary Action Bar (always clear, never clips).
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
                format!("Update Shared Look  → #{ch_name}")
            } else {
                format!("Share Look to Server  → #{ch_name}")
            }
        } else {
            "Share Look to Server".to_owned()
        };

        let mut action_bar = row().justify_between();
        let mut left_actions = row();
        if is_self && self.local.returning.is_some() {
            left_actions = left_actions.child(button(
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
        let active_guild_id_ch = active_guild_sync
            .as_ref()
            .map(|(gid, cid, _, has_post)| (*gid, *cid, *has_post));
        if is_self {
            left_actions = left_actions.child(pill_button(
                "studio-share-cta",
                share_btn_label,
                true,
                false,
                move |this, cx| {
                    if !sharing_enabled() {
                        set_setting("shareDecorations", true);
                        this.sync_local_cosmetics(cx);
                    }
                    if let Some((gid, cid, has_post)) = active_guild_id_ch {
                        this.publish_to_sync_channel(gid, cid, has_post, cx);
                    } else {
                        this.local.section = StudioSection::FriendsSync;
                        this.local.channel_picker_open = true;
                        this.show_success_toast(
                            "Pick a channel on this server to share your look!".to_owned(),
                            cx,
                        );
                        cx.notify();
                    }
                },
                cx,
            ));
        }
        action_bar = action_bar.child(left_actions);

        if target_editable {
            let mut right_actions = row();
            if is_self {
                right_actions = right_actions.child(button(
                    "studio-save-outfit",
                    "Save Outfit",
                    false,
                    |this, cx| {
                        this.local.section = StudioSection::Outfits;
                        cx.notify();
                    },
                    cx,
                ));
            }
            right_actions = right_actions
                .child(button(
                    "studio-shuffle",
                    "Shuffle",
                    false,
                    move |this, cx| this.shuffle_local_tab(kind, cx),
                    cx,
                ))
                .when(is_self, |r| {
                    r.child(pill_button(
                        "studio-undo",
                        "Undo",
                        false,
                        !can_undo,
                        |this, cx| this.undo_local_cosmetics(cx),
                        cx,
                    ))
                })
                .child(button(
                    "studio-reset-menu",
                    if reset_open { "Reset ▲" } else { "Reset ▾" },
                    reset_open,
                    |this, cx| {
                        this.local.reset_menu_open = !this.local.reset_menu_open;
                        cx.notify();
                    },
                    cx,
                ));
            action_bar = action_bar.child(right_actions);
        }
        col = col.child(action_bar);

        // Clean inline Reset dropdown mini-menu.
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
                card_box().bg(color("--background-surface-higher")).child(
                    row()
                        .child(button(
                            "reset-current-slot",
                            format!("Reset Current Slot ({slot_label})"),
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
            );
        }

        if !self.local.status.is_empty() {
            col = col.child(
                div()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(7.))
                    .bg(color("--background-base-lower"))
                    .text_size(px(12.))
                    .text_color(color("--text-strong"))
                    .child(self.local.status.clone()),
            );
        }

        if !target_editable {
            col = col.child(
                card_box().child(
                    div()
                        .text_size(px(12.))
                        .text_color(color("--text-muted"))
                        .child("This friend shared their look as view-only. You can preview it above, hide it, or switch back to your own look."),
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
            let count = self
                .local
                .catalog
                .cards
                .iter()
                .filter(|c| c.kind == tab)
                .count();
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
                    .text_size(px(if width < 400. { 11. } else { 12. }))
                    .font_weight(FontWeight(if active { 700. } else { 550. }))
                    .text_color(if active {
                        rgba(0xffffffff).into()
                    } else {
                        color("--text-default")
                    })
                    .child(div().truncate().child(label))
                    .when(width >= 370., |d| {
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
                        if let Some(pos) = this
                            .local
                            .catalog
                            .cards
                            .iter()
                            .filter(|card| card.kind == kind)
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

        // Compute filtered catalog list.
        let recent_order: Vec<Id> = self
            .local
            .qol
            .recents
            .iter()
            .filter_map(|k| {
                let (k_id, sku_s) = k.split_once(':')?;
                (k_id.parse::<i64>().ok() == Some(kind.item_kind()))
                    .then(|| sku_s.parse::<Id>().ok())
                    .flatten()
            })
            .collect();

        let filtered: Vec<catalog::Card> = match active_filter {
            CatalogFilter::Recent => recent_order
                .iter()
                .filter_map(|sku| self.local.catalog.get(kind, *sku).cloned())
                .filter(|card| {
                    query.is_empty()
                        || card.label.to_lowercase().contains(&query)
                        || card.sku.to_string().contains(&query)
                })
                .collect(),
            CatalogFilter::Favorites => self
                .local
                .catalog
                .cards
                .iter()
                .filter(|card| {
                    card.kind == kind
                        && self.local.qol.is_favorite(kind.item_kind(), card.sku)
                        && (query.is_empty()
                            || card.label.to_lowercase().contains(&query)
                            || card.sku.to_string().contains(&query))
                })
                .cloned()
                .collect(),
            CatalogFilter::Equipped => self
                .local
                .catalog
                .cards
                .iter()
                .filter(|card| card.kind == kind && selected == Some(card.sku))
                .cloned()
                .collect(),
            CatalogFilter::All => self
                .local
                .catalog
                .cards
                .iter()
                .filter(|card| {
                    card.kind == kind
                        && (query.is_empty()
                            || card.label.to_lowercase().contains(&query)
                            || card.sku.to_string().contains(&query))
                })
                .cloned()
                .collect(),
        };

        let total = filtered.len();
        let pages = total.div_ceil(PAGE).max(1);
        let index = self.local.page.min(pages - 1);
        let cards: Vec<_> = filtered.into_iter().skip(index * PAGE).take(PAGE).collect();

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

        let cols = (width / 141.).floor().max(2.);
        let tile = ((width + 8.) / cols).floor() - 8.;
        let mut grid = row().gap(px(8.));
        self.local.pins.clear();

        // Convenient 1-click "None" card on first page of `All` when something is equipped.
        if active_filter == CatalogFilter::All && index == 0 && query.is_empty() {
            let slot_name = match kind {
                Kind::Decoration => "Avatar",
                Kind::Nameplate => "Nameplate",
                Kind::Effect => "Effect",
                Kind::Frame => "Frame",
            };
            let is_none = selected.is_none();
            let none_h = if kind == Kind::Decoration {
                tile - 16.
            } else if kind == Kind::Effect {
                tile * 1.35
            } else if kind == Kind::Nameplate {
                54.
            } else {
                tile * 0.8
            };
            grid = grid.child(
                div()
                    .id("local-card-none")
                    .w(px(tile))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .p(px(6.))
                    .rounded(px(10.))
                    .border_2()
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
                            .h(px(none_h))
                            .rounded(px(6.))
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

        let animate = !crate::ui::motion::reduced()
            && crate::ui::memory_release::window_effectively_visible(window);
        let target_user = self.preview_user_for(target_id);
        let avatar = {
            let (key, _) = self.guild_avatar_source_in(&target_user, None);
            self.images.get(&key).cloned()
        };

        for card in cards {
            let id = card.sku;
            let h = if kind == Kind::Decoration {
                tile - 16.
            } else if kind == Kind::Effect {
                tile * 1.35
            } else if kind == Kind::Nameplate {
                54.
            } else {
                tile * 0.8
            };
            let is_fav = self.local.qol.is_favorite(kind.item_kind(), id);
            let is_equipped = selected == Some(id);
            let mut item = div()
                .id(SharedString::from(format!("local-card-{id}")))
                .relative()
                .w(px(tile))
                .flex()
                .flex_col()
                .gap(px(6.))
                .p(px(6.))
                .rounded(px(10.))
                .overflow_hidden()
                .border_2()
                .border_color(if is_equipped {
                    rgba(0x5865f2ff).into()
                } else {
                    color("--border-subtle")
                })
                .bg(color("--background-base-lower"))
                .cursor_pointer()
                .hover(|s| s.bg(color("--interactive-background-hover")))
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    let next = hovered.then_some((kind, id));
                    if this.local.hover_preview != next {
                        this.local.hover_preview = next;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, _, cx| this.local_equip(kind, id, cx)));

            let mut visual = div()
                .w_full()
                .relative()
                .h(px(h))
                .rounded(px(6.))
                .overflow_hidden()
                .flex()
                .justify_center()
                .items_center();
            if kind == Kind::Decoration
                && let Some(base) = avatar.clone()
            {
                visual = visual.child(
                    img(base)
                        .size(px(h / 1.2))
                        .rounded_full()
                        .object_fit(gpui::ObjectFit::Cover),
                );
            }
            let mut art = None;
            let motion = match kind {
                Kind::Decoration | Kind::Nameplate => Some(catalog::art(id, true)),
                Kind::Effect => self
                    .local
                    .catalog
                    .effects
                    .get(&id)
                    .and_then(|effect| effect.layers.first())
                    .map(|layer| layer.src.clone()),
                Kind::Frame => None,
            };
            let preset = card
                .asset
                .as_deref()
                .filter(|a| {
                    kind == Kind::Decoration
                        && !a.is_empty()
                        && a.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                })
                .map(|a| {
                    format!(
                        "https://cdn.discordapp.com/avatar-decoration-presets/{a}.png?size=160&passthrough={animate}"
                    )
                });
            for url in [motion.filter(|_| animate), preset, Some(card.picture)]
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
                self.request_image(key, url);
            }
            if let Some((key, image)) = art {
                visual = if animate && assets::animated(image.bytes()) {
                    let tile_key = format!("local-tile:{id}:{key}");
                    visual.child(self.media_tile(
                        &tile_key,
                        image,
                        crate::ui::gif_tiles::TileLook {
                            pixels: ((tile - 16.) as u32, h as u32),
                            radius: 6.,
                            cover: false,
                            post: None,
                            wanted: true,
                        },
                        cx,
                    ))
                } else {
                    visual.child(
                        img(image)
                            .absolute()
                            .inset_0()
                            .size_full()
                            .object_fit(gpui::ObjectFit::Contain),
                    )
                };
            }

            // Corner `✓` Equipped badge.
            if is_equipped {
                visual = visual.child(
                    div()
                        .absolute()
                        .top(px(4.))
                        .left(px(4.))
                        .px(px(6.))
                        .py(px(1.))
                        .rounded_full()
                        .bg(rgba(0x23a559e6))
                        .text_size(px(10.))
                        .font_weight(FontWeight(700.))
                        .text_color(rgba(0xffffffff))
                        .child("✓ Equipped"),
                );
            }

            // Corner `★` Favorite button.
            visual = visual.child(
                div()
                    .id(SharedString::from(format!("local-fav-{id}")))
                    .absolute()
                    .top(px(4.))
                    .right(px(4.))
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
            );

            item = item.child(visual).child(
                div()
                    .truncate()
                    .text_size(px(12.))
                    .font_weight(FontWeight(550.))
                    .text_color(color("--text-default"))
                    .child(card.label),
            );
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
        col = col.child(grid);

        // Collapsed advanced manual SKU/URL input (clean for normal users).
        let manual_open = self.local.advanced_manual_open;
        col = col.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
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

    fn render_outfits_tab(
        &self,
        width: f32,
        fields: &[Entity<Editor>],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let presets = self.local.qol.presets.clone();
        let auto_pub = self.local.qol.auto_publish_presets;
        let editing_id = self.local.editing_preset_id.clone();

        let mut col = div().flex().flex_col().gap(px(12.));

        col = col.child(
            card_box().child(toggle_switch_row(
                "outfit-auto-share",
                "Auto-share when switching outfits",
                "Automatically update your shared look on the active server whenever you equip a saved outfit.",
                auto_pub,
                |this, cx| {
                    if let Some(owner) = this.local.owner {
                        this.local.qol.auto_publish_presets = !this.local.qol.auto_publish_presets;
                        this.local.qol.save(owner);
                        cx.notify();
                    }
                },
                cx,
            )),
        );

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
                        .child("No saved outfits yet. Customize your look in Studio and save it above to swap anytime with 1 click!"),
                ),
            );
            return col.into_any_element();
        }

        let card_w = if width >= 540. {
            ((width - 10.) / 2.).floor()
        } else {
            width
        };
        let mut grid = div().flex().flex_wrap().gap(px(10.));

        for preset in presets {
            let is_active = self.local.data == preset.cosmetics;
            let is_renaming = editing_id.as_deref() == Some(preset.id.as_str());
            let [a, b] = preset
                .cosmetics
                .theme_colors
                .unwrap_or([0x343753, 0x191b25]);
            let banner_img = preset
                .cosmetics
                .banner
                .as_deref()
                .and_then(|src| self.local_media_by_source(src).map(|(_, img)| img));
            let banner_animated = banner_img
                .as_ref()
                .is_some_and(|i| assets::animated(i.bytes()))
                || preset
                    .cosmetics
                    .banner
                    .as_deref()
                    .is_some_and(|u| u.to_ascii_lowercase().contains(".gif"));
            let badges = preset.cosmetics.badge_chips(banner_animated);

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
                .w(px(card_w))
                .rounded(px(10.))
                .overflow_hidden()
                .bg(color("--background-base-lower"))
                .border_2()
                .border_color(if is_active {
                    rgba(0x23a559ff).into()
                } else {
                    color("--border-subtle")
                })
                .flex()
                .flex_col();

            // Mini preview thumbnail.
            card = card.child(
                div()
                    .relative()
                    .w_full()
                    .h(px(68.))
                    .overflow_hidden()
                    .bg(linear_gradient(
                        135.,
                        linear_color_stop(rgba((a << 8) | 255), 0.),
                        linear_color_stop(rgba((b << 8) | 255), 1.),
                    ))
                    .when_some(banner_img, |d, image| {
                        d.child(
                            img(image)
                                .absolute()
                                .inset_0()
                                .size_full()
                                .object_fit(gpui::ObjectFit::Cover),
                        )
                    })
                    .child(div().absolute().inset_0().bg(linear_gradient(
                        180.,
                        linear_color_stop(rgba(0x00000010), 0.),
                        linear_color_stop(rgba(0x050610cc), 1.),
                    )))
                    .when(is_active, |d| {
                        d.child(div().absolute().top(px(6.)).right(px(6.)).child(chip(
                            "Equipped ✓",
                            0x23a559ee,
                            0xffffffff,
                        )))
                    })
                    .child(
                        div()
                            .absolute()
                            .bottom(px(6.))
                            .left(px(8.))
                            .right(px(8.))
                            .flex()
                            .flex_wrap()
                            .gap(px(4.))
                            .children(if badges.is_empty() {
                                vec![chip("Default", 0xffffff22, 0xffffffff)]
                            } else {
                                badges
                                    .into_iter()
                                    .take(4)
                                    .map(|lbl| chip(lbl, 0x0b0d14bb, 0xffffffff))
                                    .collect()
                            }),
                    ),
            );

            // Body: name (or inline rename) + clean 1-click buttons.
            let mut body = div().p(px(10.)).flex().flex_col().gap(px(8.));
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
                row()
                    .child(button(
                        SharedString::from(format!("outfit-equip-{}", preset.id)),
                        if is_active { "Equipped" } else { "Equip" },
                        !is_active,
                        move |this, cx| this.apply_preset(&pid_equip, cx),
                        cx,
                    ))
                    .child(button(
                        SharedString::from(format!("outfit-share-{}", preset.id)),
                        "Equip & Share",
                        false,
                        move |this, cx| this.apply_and_share_preset(&pid_share, cx),
                        cx,
                    ))
                    .child(button(
                        SharedString::from(format!("outfit-update-{}", preset.id)),
                        "Update",
                        false,
                        move |this, cx| this.update_preset(&pid_update, cx),
                        cx,
                    ))
                    .child(button(
                        SharedString::from(format!("outfit-rename-{}", preset.id)),
                        "Rename",
                        false,
                        move |this, cx| {
                            if let Some(f) = this.local.fields.get(FIELD_PRESET_RENAME).cloned() {
                                f.update(cx, |e, _| e.set_text(&cur_name));
                            }
                            this.local.editing_preset_id = Some(pid_rename.clone());
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(danger_button(
                        SharedString::from(format!("outfit-del-{}", preset.id)),
                        "Delete",
                        move |this, cx| this.delete_preset(&pid_del, cx),
                        cx,
                    )),
            );

            card = card.child(body);
            grid = grid.child(card);
        }

        col.child(grid).into_any_element()
    }

    fn render_friends_sync_tab(
        &self,
        fields: &[Entity<Editor>],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sharing = sharing_enabled();
        let allow_edit = allow_others_to_edit();
        let auto_import = auto_import_from_chat();
        let update_in_place = self.local.update_in_place;
        let picker_open = self.local.channel_picker_open;
        let advanced_open = self.local.advanced_share_open;

        let mut col = div().flex().flex_col().gap(px(12.));

        // Simple Master Switch Card (zero internal jargon!).
        let mut switch_card = card_box().child(toggle_switch_row(
            "friends-toggle-sharing",
            "Share my look & see friends' decorations",
            "Show your custom look to friends using Gravecord and see theirs automatically.",
            sharing,
            move |this, cx| {
                set_setting("shareDecorations", !sharing);
                this.sync_local_cosmetics(cx);
                cx.notify();
            },
            cx,
        ));
        if sharing {
            switch_card = switch_card
                .child(toggle_switch_row(
                    "friends-toggle-allow-edit",
                    "Let friends customize my look",
                    "Allow friends to suggest edits to your shared decorations.",
                    allow_edit,
                    move |_, cx| {
                        set_setting("allowOthersToEdit", !allow_edit);
                        cx.notify();
                    },
                    cx,
                ))
                .child(toggle_switch_row(
                    "friends-toggle-auto-import",
                    "Auto-update looks from chat",
                    "Keep friends' looks fresh automatically when they post in synced channels.",
                    auto_import,
                    move |this, cx| {
                        set_setting("autoImportFromChat", !auto_import);
                        if !auto_import {
                            this.scan_channel_shared_cosmetics(cx);
                        }
                        cx.notify();
                    },
                    cx,
                ));
        }
        col = col.child(switch_card);

        if !sharing {
            return col.into_any_element();
        }

        // Guided Server Sync Card.
        let friend_count = self.local.shared.visible_count();
        let mut sync_card = card_box().child(
            div()
                .text_size(px(14.))
                .font_weight(FontWeight(700.))
                .text_color(color("--text-strong"))
                .child("Server Auto-Sync"),
        );

        if let Some(gid) = self.guild {
            let guild_name = self
                .stores
                .guild(gid)
                .map(|g| g.name.clone())
                .unwrap_or_else(|| "This server".to_owned());
            let primary = self.local.sync.primary_channel_for_guild(gid).cloned();
            let text_channels = self.local_cosmetics_guild_text_channels(gid);

            if let Some(cfg) = primary {
                let cid = cfg.channel_id;
                let ch_name = self
                    .channel_name_in_guild(gid, cid)
                    .unwrap_or_else(|| "channel".to_owned());
                let friends_lbl = if friend_count == 1 {
                    "1 friend active".to_owned()
                } else {
                    format!("{friend_count} friends active")
                };
                sync_card = sync_card
                    .child(
                        row()
                            .child(chip(
                                format!("Auto-Syncing with #{ch_name} · {friends_lbl}"),
                                0x24804638,
                                0x77e89bff,
                            ))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(color("--text-muted"))
                                    .child(format!("in {guild_name}")),
                            ),
                    )
                    .child(
                        row()
                            .child(button(
                                "sync-publish-now",
                                if cfg.my_last_post_id.is_some() {
                                    "Update My Look"
                                } else {
                                    "Publish My Look"
                                },
                                true,
                                move |this, cx| {
                                    this.publish_to_sync_channel(
                                        gid,
                                        cid,
                                        this.local.update_in_place,
                                        cx,
                                    );
                                },
                                cx,
                            ))
                            .child(button(
                                "sync-now-btn",
                                "Sync Now",
                                false,
                                move |this, cx| {
                                    this.sync_guild_decoration_channels(gid, true, cx);
                                    this.show_success_toast(
                                        "Syncing friends' looks…".to_owned(),
                                        cx,
                                    );
                                },
                                cx,
                            ))
                            .child(button(
                                "sync-change-ch",
                                if picker_open {
                                    "Change Channel ▲"
                                } else {
                                    "Change Channel ▾"
                                },
                                picker_open,
                                |this, cx| {
                                    this.local.channel_picker_open =
                                        !this.local.channel_picker_open;
                                    cx.notify();
                                },
                                cx,
                            ))
                            .child(button(
                                "sync-replace-post",
                                if update_in_place {
                                    "Replace Old Post: ON"
                                } else {
                                    "Replace Old Post: OFF"
                                },
                                update_in_place,
                                |this, cx| {
                                    this.local.update_in_place = !this.local.update_in_place;
                                    cx.notify();
                                },
                                cx,
                            )),
                    );
            } else {
                let first_cid = self
                    .channel
                    .filter(|&c| self.guild_of_channel(c) == Some(gid))
                    .or_else(|| text_channels.first().map(|(id, _)| *id));
                sync_card = sync_card
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(color("--text-muted"))
                            .child(format!(
                                "Pick any channel in {guild_name} to automatically sync looks with friends."
                            )),
                    )
                    .child(
                        row()
                            .child(button(
                                "sync-pick-ch",
                                if picker_open {
                                    "Choose Channel ▲"
                                } else {
                                    "Choose Channel ▾"
                                },
                                !picker_open,
                                |this, cx| {
                                    this.local.channel_picker_open = !this.local.channel_picker_open;
                                    cx.notify();
                                },
                                cx,
                            ))
                            .when_some(first_cid, |r, cid| {
                                let name = self
                                    .channel_name_in_guild(gid, cid)
                                    .unwrap_or_else(|| "channel".to_owned());
                                r.child(button(
                                    "sync-quick-publish",
                                    format!("Publish to #{name}"),
                                    false,
                                    move |this, cx| {
                                        this.publish_to_sync_channel(
                                            gid,
                                            cid,
                                            this.local.update_in_place,
                                            cx,
                                        );
                                    },
                                    cx,
                                ))
                            }),
                    );
            }

            if picker_open {
                let current_cid = self
                    .local
                    .sync
                    .primary_channel_for_guild(gid)
                    .map(|c| c.channel_id);
                let mut list = div()
                    .p(px(6.))
                    .rounded(px(8.))
                    .bg(color("--background-surface-higher"))
                    .border_1()
                    .border_color(color("--border-subtle"))
                    .flex()
                    .flex_col()
                    .gap(px(2.));
                if text_channels.is_empty() {
                    list = list.child(
                        div()
                            .p(px(6.))
                            .text_size(px(12.))
                            .text_color(color("--text-muted"))
                            .child("No text channels found in this server."),
                    );
                } else {
                    for (cid, name) in text_channels.into_iter().take(40) {
                        let is_sel = current_cid == Some(cid);
                        list = list.child(
                            div()
                                .id(SharedString::from(format!("pick-sync-ch-{cid}")))
                                .cursor_pointer()
                                .rounded(px(6.))
                                .px(px(8.))
                                .py(px(6.))
                                .flex()
                                .items_center()
                                .justify_between()
                                .bg(if is_sel {
                                    rgba(0x5865f233)
                                } else {
                                    rgba(0x00000000)
                                })
                                .hover(|s| s.bg(rgba(0x5865f226)))
                                .text_size(px(12.))
                                .font_weight(FontWeight(if is_sel { 700. } else { 500. }))
                                .text_color(color("--text-strong"))
                                .child(format!("#{name}"))
                                .when(is_sel, |d| d.child(chip("Active", 0x24804644, 0x77e89bff)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_primary_sync_channel(gid, cid, cx);
                                })),
                        );
                    }
                }
                sync_card = sync_card.child(list);
            }
        } else {
            let synced_channels = self.local.sync.all_channels();
            sync_card = sync_card.child(
                div()
                    .text_size(px(12.))
                    .text_color(color("--text-muted"))
                    .child("Open any server to pick an auto-sync channel."),
            );
            for (gid, cfg) in synced_channels {
                let cid = cfg.channel_id;
                let g_name = self
                    .stores
                    .guild(gid)
                    .map(|g| g.name.clone())
                    .unwrap_or_else(|| gid.to_string());
                let c_name = self
                    .channel_name_in_guild(gid, cid)
                    .map(|n| format!("#{n}"))
                    .unwrap_or_else(|| cid.to_string());
                sync_card = sync_card.child(
                    row()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight(600.))
                                .text_color(color("--text-default"))
                                .child(format!("{g_name} · {c_name}")),
                        )
                        .child(
                            row()
                                .child(button(
                                    SharedString::from(format!("sync-ch-{cid}")),
                                    "Sync",
                                    false,
                                    move |this, cx| {
                                        this.sync_guild_decoration_channels(gid, true, cx);
                                    },
                                    cx,
                                ))
                                .child(danger_button(
                                    SharedString::from(format!("unpin-ch-{cid}")),
                                    "Remove",
                                    move |this, cx| this.toggle_sync_channel(gid, cid, cx),
                                    cx,
                                )),
                        ),
                );
            }
        }
        col = col.child(sync_card);

        // Visual Friends List (`Synced Members`).
        let mut friends_card = card_box().child(
            row().justify_between().child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight(700.))
                    .text_color(color("--text-strong"))
                    .child(format!(
                        "Synced Members ({})",
                        self.local.shared.entries.len()
                    )),
            ),
        );

        if self.local.shared.entries.is_empty() {
            friends_card = friends_card.child(
                div()
                    .text_size(px(12.))
                    .text_color(color("--text-muted"))
                    .child("No friends synced yet. Share your look in a server channel and your friends' looks will appear here automatically!"),
            );
        } else {
            let items: Vec<_> = self
                .local
                .shared
                .entries
                .iter()
                .map(|(&uid, e)| (uid, e.clone()))
                .collect();
            for (uid, entry) in items {
                let name = self.local_user_label(uid);
                let src = entry
                    .source_guild_id
                    .and_then(|gid| self.stores.guild(gid).map(|g| g.name.clone()))
                    .unwrap_or_else(|| "Chat".to_owned());
                let banner_status = self.local.media_status.get(&(uid, "banner"));
                let banner_animated = matches!(
                    banner_status,
                    Some(MediaHydration::Ready { animated: true, .. })
                ) || entry
                    .cosmetics
                    .banner
                    .as_deref()
                    .is_some_and(|u| u.to_ascii_lowercase().contains(".gif"));
                let badges = entry.cosmetics.badge_chips(banner_animated);

                let status_badge = match banner_status {
                    Some(MediaHydration::Loading) => chip("Downloading…", 0x5865f233, 0xb7beffff),
                    Some(MediaHydration::Failed { .. }) => chip("Failed", 0xda373c33, 0xff9a9dff),
                    _ if entry.muted => chip("Hidden", 0x80848e33, 0xb5bac1ff),
                    _ => chip("Synced", 0x24804638, 0x77e89bff),
                };

                let mut actions = row();
                if entry.cosmetics.banner.is_some() {
                    let is_failed = matches!(banner_status, Some(MediaHydration::Failed { .. }));
                    actions = actions.child(button(
                        SharedString::from(format!("sm-retry-{uid}")),
                        if is_failed { "Retry" } else { "Refresh" },
                        is_failed,
                        move |this, cx| this.retry_local_media(uid, "banner", cx),
                        cx,
                    ));
                }
                if entry.editable {
                    actions = actions.child(button(
                        SharedString::from(format!("sm-edit-{uid}")),
                        "Edit Look",
                        false,
                        move |this, cx| this.select_local_target(uid, cx),
                        cx,
                    ));
                }
                actions = actions
                    .child(button(
                        SharedString::from(format!("sm-mute-{uid}")),
                        if entry.muted { "Show" } else { "Hide" },
                        entry.muted,
                        move |this, cx| this.toggle_mute_shared_user(uid, cx),
                        cx,
                    ))
                    .child(danger_button(
                        SharedString::from(format!("sm-del-{uid}")),
                        "Remove",
                        move |this, cx| this.remove_shared_user(uid, cx),
                        cx,
                    ));

                friends_card = friends_card.child(
                    div()
                        .p(px(10.))
                        .rounded(px(8.))
                        .bg(color("--background-surface-higher"))
                        .border_1()
                        .border_color(color("--border-subtle"))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(10.))
                                        .min_w_0()
                                        .flex_1()
                                        .child(self.render_mini_avatar(uid, 34.))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .flex()
                                                .flex_col()
                                                .gap(px(2.))
                                                .child(
                                                    row()
                                                        .child(
                                                            div()
                                                                .truncate()
                                                                .text_size(px(13.))
                                                                .font_weight(FontWeight(700.))
                                                                .text_color(color("--text-strong"))
                                                                .child(name),
                                                        )
                                                        .child(chip(src, 0xffffff14, 0xb5bac1ff)),
                                                )
                                                .child(
                                                    div().flex().flex_wrap().gap(px(4.)).children(
                                                        if badges.is_empty() {
                                                            vec![chip(
                                                                "Default", 0xffffff10, 0xb5bac1ff,
                                                            )]
                                                        } else {
                                                            badges
                                                                .into_iter()
                                                                .map(|b| {
                                                                    chip(
                                                                        b,
                                                                        if b == "GIF Banner" {
                                                                            0x5865f22e
                                                                        } else {
                                                                            0xffffff14
                                                                        },
                                                                        if b == "GIF Banner" {
                                                                            0xb7beffff
                                                                        } else {
                                                                            0xdcdddeff
                                                                        },
                                                                    )
                                                                })
                                                                .collect()
                                                        },
                                                    ),
                                                ),
                                        ),
                                )
                                .child(status_badge),
                        )
                        .child(actions),
                );
            }
        }
        col = col.child(friends_card);

        // Collapsed "Advanced / Manual Share Code" Accordion (closed by default).
        let import_editor = fields[FIELD_IMPORT].clone();
        let paste_import_editor = fields[FIELD_IMPORT].clone();
        let has_friends = !self.local.shared.entries.is_empty();
        col = col.child(
            card_box()
                .child(
                    div()
                        .id("toggle-advanced-share")
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(13.))
                        .font_weight(FontWeight(650.))
                        .text_color(color("--text-muted"))
                        .hover(|s| s.text_color(color("--text-strong")))
                        .child(if advanced_open {
                            "▼ Advanced / Manual Share Code"
                        } else {
                            "▶ Advanced / Manual Share Code"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.local.advanced_share_open = !this.local.advanced_share_open;
                            cx.notify();
                        })),
                )
                .when(advanced_open, |c| {
                    c.child(
                        div()
                            .text_size(px(12.))
                            .text_color(color("--text-muted"))
                            .child("Copy or import raw gravecord-decor:v1: share codes and group packs manually."),
                    )
                    .child(
                        row()
                            .child(button(
                                "adv-copy-my-code",
                                "Copy My Code",
                                false,
                                |this, cx| this.local_copy_share(false, false, cx),
                                cx,
                            ))
                            .child(button(
                                "adv-share-chat",
                                "Send Code to Chat",
                                false,
                                |this, cx| this.local_copy_share(false, true, cx),
                                cx,
                            ))
                            .when(has_friends, |r| {
                                r.child(button(
                                    "adv-copy-pack",
                                    "Copy Group Pack",
                                    false,
                                    |this, cx| this.local_copy_share(true, false, cx),
                                    cx,
                                ))
                                .child(button(
                                    "adv-share-pack-chat",
                                    "Send Pack to Chat",
                                    false,
                                    |this, cx| this.local_copy_share(true, true, cx),
                                    cx,
                                ))
                            }),
                    )
                    .child(
                        row()
                            .child(field(import_editor.clone()))
                            .child(button(
                                "adv-import-code",
                                "Import",
                                true,
                                move |this, cx| {
                                    let raw = import_editor.read(cx).text().to_owned();
                                    this.local_import_text(&raw, cx);
                                },
                                cx,
                            ))
                            .child(button(
                                "adv-paste-import",
                                "Paste & Import",
                                false,
                                move |this, cx| {
                                    let Some(raw) =
                                        cx.read_from_clipboard().and_then(|c| c.text())
                                    else {
                                        this.local.status = "Clipboard has no text.".to_owned();
                                        cx.notify();
                                        return;
                                    };
                                    paste_import_editor.update(cx, |e, _| e.set_text(&raw));
                                    this.local_import_text(&raw, cx);
                                },
                                cx,
                            )),
                    )
                }),
        );

        col.into_any_element()
    }

    pub(super) fn decorations_page(
        &mut self,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if !crate::plugin_on!("LocalCosmetics") {
            return vec![];
        }
        let Some(owner) = self.local.owner else {
            return vec![];
        };
        if self.local.fields.len() < 6 {
            self.local.fields.clear();
            self.local.events.clear();
            for (i, prompt) in [
                "Search decorations by name…",
                "Item ID, asset hash, or URL",
                "Paste gravecord-decor:v1: code or JSON",
                "Name this outfit (e.g. Cozy Night)",
                "https://example.com/banner.gif",
                "New outfit name",
            ]
            .into_iter()
            .enumerate()
            {
                let e = cx.new(|cx| {
                    let mut e = Editor::new(crate::ui::editor_style(), cx);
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
                        this.local.section = sec;
                        this.local.reset_menu_open = false;
                        cx.notify();
                    })),
            );
        }

        let body = match active_section {
            StudioSection::Studio => {
                self.render_studio_tab(target_id, owner, width, &fields, window, cx)
            }
            StudioSection::Outfits => self.render_outfits_tab(width, &fields, cx),
            StudioSection::FriendsSync => self.render_friends_sync_tab(&fields, cx),
        };

        vec![
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .text_color(color("--text-default"))
                .child(nav)
                .child(body)
                .into_any_element(),
        ]
    }
}
