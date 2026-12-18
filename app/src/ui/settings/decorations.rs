//! The device-only & shared decoration collection. Only the active page asks for thumbnail art.
use crate::editor::{Editor, EditorEvent};
use crate::plugins::local_cosmetics::{
    allow_others_to_edit, auto_import_from_chat, decode_share, set_setting, sharing_enabled,
};
use crate::ui::{
    Root, color,
    local_cosmetics::{assets, catalog},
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
const TABS: [(Kind, &str); 4] = [
    (Kind::Decoration, "Avatars"),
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

fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    active: bool,
    action: impl Fn(&mut Root, &mut Context<Root>) + 'static,
    cx: &mut Context<Root>,
) -> AnyElement {
    div()
        .id(id.into())
        .flex_none()
        .cursor_pointer()
        .rounded(px(7.))
        .px(px(10.))
        .py(px(7.))
        .bg(if active {
            rgba(0x5865f2ff).into()
        } else {
            color("--background-mod-normal")
        })
        .hover(|s| s.bg(rgba(0x5865f2cc)))
        .text_color(if active {
            rgba(0xffffffff).into()
        } else {
            color("--text-strong")
        })
        .text_size(px(13.))
        .font_weight(FontWeight(550.))
        .child(label.into())
        .on_click(cx.listener(move |this, _, _, cx| action(this, cx)))
        .into_any_element()
}

fn row() -> gpui::Div {
    div().flex().flex_wrap().items_center().gap(px(6.))
}

fn field(editor: Entity<Editor>) -> gpui::Div {
    div()
        .flex_1()
        .min_w(px(112.))
        .h(px(34.))
        .px(px(9.))
        .flex()
        .items_center()
        .rounded(px(7.))
        .bg(color("--background-base-lower"))
        .border_1()
        .border_color(color("--border-subtle"))
        .child(div().w_full().overflow_hidden().child(editor))
}

impl Root {
    pub(in crate::ui) fn open_decorations(&mut self, kind: Option<Kind>, cx: &mut Context<Self>) {
        if !crate::plugin_on!("LocalCosmetics") {
            return;
        }
        self.local.tab = kind.or(self.local.tab);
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
        self.local.status.clear();
        cx.notify();
    }

    fn local_clear(&mut self, what: &str, cx: &mut Context<Self>) {
        let Some(target) = self.local_active_target() else {
            return;
        };
        if !self.local_target_editable(target) {
            self.local.status = "This user's shared decorations are view-only.".to_owned();
            cx.notify();
            return;
        }
        let Some(mut c) = self.local_cosmetics_of_target(target).cloned() else {
            return;
        };
        match what {
            "Avatar" => c.avatar_decoration = None,
            "Nameplate" => {
                c.nameplate_picture = None;
                c.nameplate_palette = None;
            }
            "Effect" => c.profile_effect_sku = None,
            "Frame" => c.profile_frame_sku = None,
            _ => c = Default::default(),
        }
        self.save_local_target(target, c, cx);
    }

    fn local_manual(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.local_active_target() else {
            return;
        };
        if !self.local_target_editable(target) {
            self.local.status = "This user's shared decorations are view-only.".to_owned();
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
                    "Enter a SKU or collectible URL. Avatar art also accepts an asset hash.".into();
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
                "Invalid decoration share code. Paste a gravecord-decor:v1: code or JSON."
                    .to_owned();
            cx.notify();
            return;
        };
        let (applied, single_id) = self.apply_shared_payload(payload, None, cx);
        if applied == 0 {
            self.local.status = "No valid user entries found in that share code.".to_owned();
            cx.notify();
            return;
        }
        if let Some(uid) = single_id {
            self.local.target = Some(uid);
        }
        self.local.status = format!("Imported shared decorations for {applied} user(s).");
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
                        self.local.status = "Group pack shared without local file:// banners — use Publish to Sync Channel or Share Mine in Chat to attach your local banner.".to_owned();
                        cx.notify();
                    }
                } else {
                    cx.write_to_clipboard(ClipboardItem::new_string(code));
                    self.local.status = if stripped_local {
                        "Share code copied! (Local file:// banner omitted in text — use Publish to Sync Channel or Share Mine in Chat to attach it.)".to_owned()
                    } else {
                        "Share code copied to clipboard!".to_owned()
                    };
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

    fn local_preview(
        &self,
        target_id: Id,
        width: f32,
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
        let height = 208.;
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
        div()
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
            )))
            .child(
                div()
                    .absolute()
                    .bottom(px(24.))
                    .left(px(20.))
                    .right(px(20.))
                    .flex()
                    .gap(px(16.))
                    .items_center()
                    .child(self.profile_avatar_in(&user, None, &status, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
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
                            ),
                    ),
            )
            .children(fx)
            .children(front)
            .child(preview_corners())
            .into_any_element()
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
        if self.local.fields.len() < 4 {
            self.local.fields.clear();
            self.local.events.clear();
            for (i, prompt) in [
                "Search by name or SKU",
                "SKU, asset hash or URL",
                "Paste shared decoration code (gravecord-decor:v1:...) or JSON",
                "New outfit / preset name",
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
                        cx.notify();
                    },
                ));
                self.local.fields.push(e);
            }
        }

        let target_id = self.local_active_target().unwrap_or(owner);
        let is_self = target_id == owner;
        let target_editable = self.local_target_editable(target_id);
        let target_label = self.local_user_label(target_id);
        let sharing = sharing_enabled();
        let allow_edit = allow_others_to_edit();
        let auto_import = auto_import_from_chat();

        let fields = self.local.fields.clone();
        let kind = self.local.tab.unwrap_or(Kind::Decoration);
        let query = fields[0].read(cx).text().trim().to_lowercase();

        let mut sharing_box = div()
            .p(px(12.))
            .rounded(px(10.))
            .bg(color("--background-base-lower"))
            .border_1()
            .border_color(color("--border-subtle"))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                row()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight(650.))
                            .text_color(color("--text-strong"))
                            .child("Shared & Collaborative Decorations"),
                    )
                    .child(button(
                        "toggle-sharing",
                        if sharing { "Sharing: ON" } else { "Sharing: OFF" },
                        sharing,
                        move |this, cx| {
                            set_setting("shareDecorations", !sharing);
                            this.sync_local_cosmetics(cx);
                            cx.notify();
                        },
                        cx,
                    )),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(color("--text-muted"))
                    .child("Enable sharing to see decorations shared by other Gravecord users, export your own decoration code (or a group pack), and edit others' shared decorations when they allow it."),
            );

        if sharing {
            let mut share_controls = row()
                .child(button(
                    "toggle-allow-edit",
                    if allow_edit {
                        "Others Can Edit Mine: ON"
                    } else {
                        "Others Can Edit Mine: OFF"
                    },
                    allow_edit,
                    move |_, cx| {
                        set_setting("allowOthersToEdit", !allow_edit);
                        cx.notify();
                    },
                    cx,
                ))
                .child(button(
                    "toggle-auto-import",
                    if auto_import {
                        "Auto-Apply from Chat: ON"
                    } else {
                        "Auto-Apply from Chat: OFF"
                    },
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

            share_controls = share_controls
                .child(button(
                    "copy-my-code",
                    if is_self {
                        "Copy My Code"
                    } else {
                        "Copy Target Code"
                    },
                    false,
                    |this, cx| this.local_copy_share(false, false, cx),
                    cx,
                ))
                .child(button(
                    "share-my-chat",
                    if is_self {
                        "Share Mine in Chat"
                    } else {
                        "Share Target in Chat"
                    },
                    true,
                    |this, cx| this.local_copy_share(false, true, cx),
                    cx,
                ));

            if !self.local.shared.entries.is_empty() {
                share_controls = share_controls
                    .child(button(
                        "copy-pack",
                        "Copy Group Pack",
                        false,
                        |this, cx| this.local_copy_share(true, false, cx),
                        cx,
                    ))
                    .child(button(
                        "share-pack-chat",
                        "Share Pack in Chat",
                        false,
                        |this, cx| this.local_copy_share(true, true, cx),
                        cx,
                    ));
            }

            let import_row = row()
                .child(field(fields[FIELD_IMPORT].clone()))
                .child(button(
                    "import-code",
                    "Import",
                    true,
                    |this, cx| {
                        let raw = this.local.fields[FIELD_IMPORT].read(cx).text().to_owned();
                        this.local_import_text(&raw, cx);
                    },
                    cx,
                ))
                .child(button(
                    "paste-import",
                    "Paste & Import",
                    false,
                    |this, cx| {
                        let Some(raw) = cx.read_from_clipboard().and_then(|c| c.text()) else {
                            this.local.status = "Clipboard has no text.".to_owned();
                            cx.notify();
                            return;
                        };
                        let f_import = this.local.fields[FIELD_IMPORT].clone();
                        f_import.update(cx, |e, _| e.set_text(&raw));
                        this.local_import_text(&raw, cx);
                    },
                    cx,
                ));

            let mut target_row = row().child(button(
                "target-me",
                format!("Me ({})", self.local_user_label(owner)),
                is_self,
                move |this, cx| this.select_local_target(owner, cx),
                cx,
            ));

            let shared_ids: Vec<(Id, bool)> = self
                .local
                .shared
                .entries
                .iter()
                .map(|(&uid, e)| (uid, e.editable))
                .collect();
            for (uid, can_edit) in shared_ids {
                let name = self.local_user_label(uid);
                let tag = if can_edit { "" } else { " (view-only)" };
                target_row = target_row.child(button(
                    SharedString::from(format!("target-{uid}")),
                    format!("{name}{tag}"),
                    target_id == uid,
                    move |this, cx| this.select_local_target(uid, cx),
                    cx,
                ));
            }

            let active_sync_target = self
                .guild
                .and_then(|gid| {
                    self.local
                        .sync
                        .channels_for_guild(gid)
                        .first()
                        .map(|c| (gid, c.channel_id))
                        .or_else(|| {
                            self.channel
                                .filter(|&cid| self.guild_of_channel(cid) == Some(gid))
                                .map(|cid| (gid, cid))
                        })
                })
                .or_else(|| {
                    self.local
                        .sync
                        .all_channels()
                        .into_iter()
                        .next()
                        .map(|(gid, cfg)| (gid, cfg.channel_id))
                });
            let update_in_place = self.local.update_in_place;
            let mut sync_row = row();
            if let Some((gid, cid)) = active_sync_target {
                sync_row = sync_row
                    .child(button(
                        "publish-sync-channel",
                        "Publish to Sync Channel",
                        true,
                        move |this, cx| {
                            this.publish_to_sync_channel(gid, cid, this.local.update_in_place, cx);
                        },
                        cx,
                    ))
                    .child(button(
                        "toggle-update-in-place",
                        if update_in_place {
                            "Update Previous Post: ON"
                        } else {
                            "Update Previous Post: OFF"
                        },
                        update_in_place,
                        |this, cx| {
                            this.local.update_in_place = !this.local.update_in_place;
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(button(
                        "sync-server-now",
                        "Sync Server Decorations",
                        false,
                        move |this, cx| {
                            this.sync_guild_decoration_channels(gid, true, cx);
                            this.show_success_toast("Syncing server decorations…".to_owned(), cx);
                        },
                        cx,
                    ));
            }
            let synced_count = self.local.shared.entries.len();
            let drawer_open = self.local.show_synced_drawer;
            sync_row = sync_row.child(button(
                "toggle-synced-drawer",
                if drawer_open {
                    format!("Synced Members ({synced_count}) ▲")
                } else {
                    format!("Synced Members ({synced_count}) ▼")
                },
                drawer_open,
                |this, cx| {
                    this.local.show_synced_drawer = !this.local.show_synced_drawer;
                    cx.notify();
                },
                cx,
            ));

            sharing_box = sharing_box
                .child(share_controls)
                .child(sync_row)
                .child(import_row)
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight(600.))
                        .text_color(color("--text-muted"))
                        .child("Editing target:"),
                )
                .child(target_row);

            if drawer_open {
                let mut drawer = div()
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(color("--background-surface-higher"))
                    .border_1()
                    .border_color(color("--border-subtle"))
                    .flex()
                    .flex_col()
                    .gap(px(8.));

                let sync_channels = self.local.sync.all_channels();
                if !sync_channels.is_empty() {
                    drawer = drawer.child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(650.))
                            .text_color(color("--text-strong"))
                            .child("Registered Sync Channels"),
                    );
                    for (gid, cfg) in sync_channels {
                        let cid = cfg.channel_id;
                        let g_name = self
                            .stores
                            .guild(gid)
                            .map(|g| g.name.clone())
                            .unwrap_or_else(|| gid.to_string());
                        let c_name = self
                            .stores
                            .guild(gid)
                            .and_then(|g| g.channels.iter().find(|c| c.id == cid))
                            .map(|c| format!("#{}", c.name))
                            .unwrap_or_else(|| cid.to_string());
                        drawer = drawer.child(
                            row()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(12.))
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
                                        .child(button(
                                            SharedString::from(format!("unpin-ch-{cid}")),
                                            "Remove",
                                            false,
                                            move |this, cx| this.toggle_sync_channel(gid, cid, cx),
                                            cx,
                                        )),
                                ),
                        );
                    }
                }

                drawer = drawer.child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight(650.))
                        .text_color(color("--text-strong"))
                        .child("Synced Members"),
                );
                if self.local.shared.entries.is_empty() {
                    drawer = drawer.child(
                        div()
                            .text_size(px(12.))
                            .text_color(color("--text-muted"))
                            .child("No synced members yet. Post or view a decoration code in any server channel."),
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
                            .unwrap_or_else(|| "Manual / Chat".to_owned());
                        let banner_state = match self.local.media_status.get(&(uid, "banner")) {
                            Some(crate::ui::local_cosmetics::MediaHydration::Loading) => {
                                "Banner: Loading…"
                            }
                            Some(crate::ui::local_cosmetics::MediaHydration::Ready {
                                animated: true,
                                ..
                            }) => "Banner: Animated Ready",
                            Some(crate::ui::local_cosmetics::MediaHydration::Ready {
                                animated: false,
                                ..
                            }) => "Banner: Static Ready",
                            Some(crate::ui::local_cosmetics::MediaHydration::Failed { .. }) => {
                                "Banner: Failed"
                            }
                            None => "Banner: None",
                        };
                        let mut acts = row();
                        if entry.cosmetics.banner.is_some() {
                            acts = acts.child(button(
                                SharedString::from(format!("sm-retry-{uid}")),
                                "Retry",
                                false,
                                move |this, cx| this.retry_local_media(uid, "banner", cx),
                                cx,
                            ));
                        }
                        acts = acts
                            .child(button(
                                SharedString::from(format!("sm-mute-{uid}")),
                                if entry.muted { "Show" } else { "Hide" },
                                entry.muted,
                                move |this, cx| this.toggle_mute_shared_user(uid, cx),
                                cx,
                            ))
                            .when(entry.editable, |r| {
                                r.child(button(
                                    SharedString::from(format!("sm-edit-{uid}")),
                                    "Edit",
                                    false,
                                    move |this, cx| this.select_local_target(uid, cx),
                                    cx,
                                ))
                            })
                            .child(button(
                                SharedString::from(format!("sm-del-{uid}")),
                                "Reset",
                                false,
                                move |this, cx| this.remove_shared_user(uid, cx),
                                cx,
                            ));
                        drawer = drawer.child(
                            row()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(color("--text-default"))
                                        .child(format!(
                                            "{name} · {src} · {} · {banner_state}",
                                            entry.cosmetics.summary().join(", ")
                                        )),
                                )
                                .child(acts),
                        );
                    }
                }
                sharing_box = sharing_box.child(drawer);
            }

            if !is_self {
                sharing_box = sharing_box.child(
                    row()
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(color("--text-strong"))
                                .child(if target_editable {
                                    format!("Editing {target_label}'s shared decorations (share back after editing so they see your updates).")
                                } else {
                                    format!("Viewing {target_label}'s shared decorations (shared as view-only).")
                                }),
                        )
                        .child(button(
                            "remove-shared-target",
                            "Remove User",
                            false,
                            move |this, cx| this.remove_shared_user(target_id, cx),
                            cx,
                        )),
                );
            }
        }

        let mut page = div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .text_color(color("--text-default"))
            .child(self.local_preview(target_id, width, window, cx))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(color("--text-muted"))
                    .child(if is_self {
                        "Your local decorations are visible to you on this device, and to other Gravecord users when you share your code."
                    } else if target_editable {
                        "Editing another user's shared decorations. Share the updated code back so everyone sees the changes."
                    } else {
                        "Viewing another user's shared decorations (view-only)."
                    }),
            )
            .child(sharing_box);

        if !self.local.status.is_empty() {
            page = page.child(
                div()
                    .text_size(px(13.))
                    .text_color(color("--text-strong"))
                    .child(self.local.status.clone()),
            );
        }

        if target_editable {
            let mut bar = row();
            if is_self && self.local.returning.is_some() {
                bar = bar.child(button(
                    "return-main",
                    "Back to Main Profile",
                    true,
                    |this, cx| {
                        this.profile_editor = this.local.returning.take();
                        this.close_settings(cx);
                    },
                    cx,
                ));
            }
            for item in ["Reset All", "Avatar", "Nameplate", "Effect", "Frame"] {
                bar = bar.child(button(
                    format!("clear-{item}"),
                    item,
                    false,
                    move |this, cx| this.local_clear(item, cx),
                    cx,
                ));
            }
            page = page.child(bar);
        }

        let mut tabs = div()
            .flex()
            .w_full()
            .gap(px(2.))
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
            tabs = tabs.child(
                div()
                    .id(SharedString::from(format!("tab-{label}")))
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .py(px(7.))
                    .items_center()
                    .cursor_pointer()
                    .rounded(px(7.))
                    .when(tab == kind, |d| {
                        d.bg(rgba(0x5865f2ff)).text_color(rgba(0xffffffff))
                    })
                    .hover(|s| s.bg(rgba(0x5865f288)))
                    .text_size(px(if width < 365. { 10. } else { 13. }))
                    .child(label)
                    .child(div().text_size(px(11.)).child(count.to_string()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.local.tab = Some(tab);
                        this.local.page = 0;
                        cx.notify();
                    })),
            );
        }
        page = page.child(tabs);
        if is_self {
            let presets = self.local.qol.presets.clone();
            let auto_pub = self.local.qol.auto_publish_presets;
            let mut preset_box = div()
                .p(px(12.))
                .rounded(px(10.))
                .bg(color("--background-base-lower"))
                .border_1()
                .border_color(color("--border-subtle"))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    row()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight(650.))
                                .text_color(color("--text-strong"))
                                .child("Outfits & Presets"),
                        )
                        .child(button(
                            "preset-auto-pub",
                            if auto_pub {
                                "Auto-Publish Switch: ON"
                            } else {
                                "Auto-Publish Switch: OFF"
                            },
                            auto_pub,
                            |this, cx| {
                                if let Some(owner) = this.local.owner {
                                    this.local.qol.auto_publish_presets =
                                        !this.local.qol.auto_publish_presets;
                                    this.local.qol.save(owner);
                                    cx.notify();
                                }
                            },
                            cx,
                        )),
                )
                .child(
                    row()
                        .child(field(fields[FIELD_PRESET].clone()))
                        .child(button(
                            "save-preset",
                            "Save Current Outfit",
                            true,
                            |this, cx| {
                                let name =
                                    this.local.fields[FIELD_PRESET].read(cx).text().to_owned();
                                this.save_preset(name, cx);
                                this.local.fields[FIELD_PRESET].update(cx, |e, _| e.set_text(""));
                            },
                            cx,
                        )),
                );
            if !presets.is_empty() {
                let mut chips = row();
                for p in presets {
                    let pid_apply = p.id.clone();
                    let pid_del = p.id.clone();
                    chips = chips.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .child(button(
                                SharedString::from(format!("preset-apply-{}", p.id)),
                                p.name.clone(),
                                self.local.data == p.cosmetics,
                                move |this, cx| this.apply_preset(&pid_apply, cx),
                                cx,
                            ))
                            .child(button(
                                SharedString::from(format!("preset-del-{}", p.id)),
                                "×",
                                false,
                                move |this, cx| this.delete_preset(&pid_del, cx),
                                cx,
                            )),
                    );
                }
                preset_box = preset_box.child(chips);
            }
            page = page.child(preset_box);
        }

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
        if target_editable {
            let fav_only = self.local.filter_favorites;
            let recent_cards: Vec<(Id, String)> = self
                .local
                .qol
                .recents
                .iter()
                .filter_map(|k| {
                    let (k_id, sku_s) = k.split_once(':')?;
                    if k_id.parse::<i64>().ok() != Some(kind.item_kind()) {
                        return None;
                    }
                    let sku = sku_s.parse::<Id>().ok()?;
                    let label = self
                        .local
                        .catalog
                        .get(kind, sku)
                        .map(|card| card.label.clone())
                        .unwrap_or_else(|| sku.to_string());
                    Some((sku, label))
                })
                .take(6)
                .collect();
            page = page
                .child(
                    row()
                        .child(field(fields[FIELD_SEARCH].clone()))
                        .child(button(
                            "filter-favorites",
                            if fav_only {
                                "★ Favorites: ON"
                            } else {
                                "★ Favorites"
                            },
                            fav_only,
                            |this, cx| {
                                this.local.filter_favorites = !this.local.filter_favorites;
                                this.local.page = 0;
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(button(
                            "shuffle-tab",
                            "Shuffle",
                            false,
                            move |this, cx| this.shuffle_local_tab(kind, cx),
                            cx,
                        ))
                        .when_some(selected, |r, eq_sku| {
                            r.child(button(
                                "jump-equipped",
                                "Jump to Equipped",
                                false,
                                move |this, cx| {
                                    this.local.filter_favorites = false;
                                    this.local.fields[FIELD_SEARCH]
                                        .update(cx, |e, _| e.set_text(""));
                                    if let Some(pos) = this
                                        .local
                                        .catalog
                                        .cards
                                        .iter()
                                        .filter(|c| c.kind == kind)
                                        .position(|c| c.sku == eq_sku)
                                    {
                                        this.local.page = pos / PAGE;
                                    }
                                    cx.notify();
                                },
                                cx,
                            ))
                        })
                        .child(button(
                            "real-profile",
                            "None / Use Real Profile",
                            false,
                            move |this, cx| {
                                this.local_clear(
                                    match kind {
                                        Kind::Decoration => "Avatar",
                                        Kind::Nameplate => "Nameplate",
                                        Kind::Effect => "Effect",
                                        Kind::Frame => "Frame",
                                    },
                                    cx,
                                )
                            },
                            cx,
                        )),
                )
                .when(!recent_cards.is_empty(), |p| {
                    let mut strip = row().child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(600.))
                            .text_color(color("--text-muted"))
                            .child("Recent:"),
                    );
                    for (sku, r_label) in recent_cards {
                        strip = strip.child(button(
                            SharedString::from(format!("recent-{sku}")),
                            r_label,
                            selected == Some(sku),
                            move |this, cx| this.local_equip(kind, sku, cx),
                            cx,
                        ));
                    }
                    p.child(strip)
                })
                .child(
                    row()
                        .child(field(fields[FIELD_MANUAL].clone()))
                        .child(button(
                            "manual",
                            "Equip",
                            true,
                            |this, cx| this.local_manual(cx),
                            cx,
                        )),
                );
        }

        if !target_editable {
            return vec![page.into_any_element()];
        }

        let fav_only = self.local.filter_favorites;
        let matches = || {
            self.local.catalog.cards.iter().filter(|c| {
                c.kind == kind
                    && (!fav_only || self.local.qol.is_favorite(kind.item_kind(), c.sku))
                    && (query.is_empty()
                        || c.label.to_lowercase().contains(&query)
                        || c.sku.to_string().contains(&query))
            })
        };
        let total = matches().count();
        let pages = total.div_ceil(PAGE).max(1);
        let index = self.local.page.min(pages - 1);
        let cards: Vec<_> = matches().skip(index * PAGE).take(PAGE).cloned().collect();
        let nav = |cx: &mut Context<Self>| {
            row()
                .justify_between()
                .child(button(
                    "prev-page",
                    "Prev",
                    false,
                    move |this, cx| {
                        this.local.page = index.saturating_sub(1);
                        cx.notify();
                    },
                    cx,
                ))
                .child(
                    div()
                        .text_size(px(13.))
                        .child(format!("{} / {pages}", index + 1)),
                )
                .child(button(
                    "next-page",
                    "Next",
                    false,
                    move |this, cx| {
                        this.local.page = (index + 1).min(pages - 1);
                        cx.notify();
                    },
                    cx,
                ))
        };
        page = page.child(nav(cx));
        let cols = (width / 141.).floor().max(2.);
        let tile = ((width + 8.) / cols).floor() - 8.;
        let mut grid = row().gap(px(8.));
        self.local.pins.clear();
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
                .w(px(tile))
                .flex()
                .flex_col()
                .gap(px(6.))
                .p(px(6.))
                .rounded(px(10.))
                .overflow_hidden()
                .border_2()
                .border_color(if is_equipped {
                    rgba(0x8795ffff).into()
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
            let preset = card.asset.as_deref().filter(|a| kind == Kind::Decoration && !a.is_empty()
                && a.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b,b'_'|b'-')))
                .map(|a| format!("https://cdn.discordapp.com/avatar-decoration-presets/{a}.png?size=160&passthrough={animate}"));
            for url in [motion.filter(|_| animate), preset, Some(card.picture)]
                .into_iter()
                .flatten()
            {
                if !url.starts_with("https://cdn.discordapp.com/")
                    && !url.starts_with("https://media.discordapp.net/")
                {
                    continue;
                }
                // Keep the original animation bytes separate from fitted storefront stills.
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
            item = item.child(visual).child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(4.))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_size(px(12.))
                            .child(card.label),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("local-fav-{id}")))
                            .flex_none()
                            .px(px(4.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(if is_fav {
                                rgba(0xfee75cff).into()
                            } else {
                                color("--text-subtle")
                            })
                            .child(if is_fav { "★" } else { "☆" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_favorite_item(kind, id, cx);
                            })),
                    ),
            );
            grid = grid.child(item);
        }
        if total == 0 {
            grid = grid.child(if query.is_empty() {
                "No items loaded yet."
            } else {
                "No matches."
            });
        }
        vec![page.child(grid).into_any_element()]
    }
}
